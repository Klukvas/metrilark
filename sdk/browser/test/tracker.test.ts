import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import process from 'node:process';
import { setImmediate } from 'node:timers/promises';
import { createTracker, type Tracker } from '../src/index';
import { LIMITS, NON_RETRY_STATUSES, byteLength } from '../src/limits';
import type { Notice } from '../src/types';
import { LINEAR_BOUND_MS } from './linear-bound';
import { publicId } from './ids';
const trackers: Tracker[] = [];
let count = 0;
let events: EventTarget;
beforeEach(() => {
  count += 1;
  events = new EventTarget();
  vi.stubGlobal('location', new URL('https://example.com/orders/123456?email=private#fragment'));
  vi.stubGlobal('document', { referrer: 'https://www.google.com/search?q=private' });
  const move = (_data: unknown, _unused: string, url?: string | URL | null): void => { if (url) vi.stubGlobal('location', new URL(url, location.href)); };
  vi.stubGlobal('history', { pushState: move, replaceState: move });
  vi.stubGlobal('addEventListener', events.addEventListener.bind(events));
  vi.stubGlobal('removeEventListener', events.removeEventListener.bind(events));
  vi.stubGlobal('localStorage', new Proxy({}, { get: () => { throw new Error('Storage must not be read'); } }));
  vi.stubGlobal('sessionStorage', new Proxy({}, { get: () => { throw new Error('Storage must not be read'); } }));
  vi.stubGlobal('fetch', vi.fn(async (_url, init) => Response.json({ results: (JSON.parse(String(init?.body)).events ?? [JSON.parse(String(init?.body))]).map((event: { event_id: string }, index: number) => ({ index, event_id: event.event_id, status: 'accepted' })) }, { status: 202 })));
});
afterEach(() => { events.dispatchEvent(new Event('pageshow')); trackers.forEach(tracker => tracker.destroy()); trackers.length = 0; vi.restoreAllMocks(); vi.unstubAllGlobals(); });
// A 429 whose Retry-After (the 300 s ceiling) outlasts the rest of the 15 min budget:
// the wall clock jumps so the event has less than 300 s left (ADR-0002 §11).
const exhaustingRetry = (code = 'rate_limited'): Response => {
  const now = Date.now(); vi.spyOn(Date, 'now').mockReturnValue(now + LIMITS.budgetMs - 300_000);
  return Response.json({ code }, { status: 429, headers: { 'Retry-After': '300' } });
};
const tracker = (overrides: Partial<Parameters<typeof createTracker>[0]> = {}): Tracker => {
  const instance = createTracker({ project: publicId(count), endpoint: 'https://ingest.example/v1/events', mode: 'manual', ...overrides }); trackers.push(instance); return instance;
};
it('manual mode emits no automatic navigation events and uses sanitized context', async () => {
  const instance = tracker(); history.pushState({}, '', '/pricing?gclid=private'); expect(fetch).not.toHaveBeenCalled();
  const id = instance.track('signup', { customer_email: 'private@example.com', plan: 'pro' }); await instance.flush(); expect(id).toMatch(/-7/);
  const call = vi.mocked(fetch).mock.calls[0]; const body = JSON.parse(String(call?.[1]?.body)); expect(body.events[0]).toMatchObject({ url: 'https://example.com/pricing', referrer: 'https://google.com/', properties: { plan: 'pro' } });
});
it('auto mode captures initial load, push/replace/popstate, ignores hash and repeated URL', async () => {
  const instance = tracker({ mode: 'auto' }); history.pushState({}, '', '/pricing'); history.replaceState({}, '', '/plans'); history.replaceState({}, '', '/plans#top'); events.dispatchEvent(new Event('popstate'));
  await instance.flush(); const body = JSON.parse(String(vi.mocked(fetch).mock.calls[0]?.[1]?.body)); expect(body.events).toHaveLength(3); instance.destroy();
  const total = vi.mocked(fetch).mock.calls.length; history.pushState({}, '', '/destroyed'); await instance.flush(); expect(vi.mocked(fetch).mock.calls.length).toBe(total);
});
it('contains throwing callbacks on validation, warning and network result paths', async () => {
  const callback = vi.fn(() => { throw new Error('secret payload'); }); const instance = tracker({ onResult: callback });
  expect(() => instance.track('bad name')).not.toThrow(); expect(() => instance.track('signup', { seats: 123456789 })).not.toThrow(); await expect(instance.flush()).resolves.toBeUndefined(); expect(callback).toHaveBeenCalledTimes(3);
});
it('rejects unsafe endpoint and backend credentials without echoing input', () => {
  for (const endpoint of ['http://ingest.example/v1/events', 'https://user:secret@ingest.example/v1/events', 'https://ingest.example/wrong', 'https://ingest.example/v1/events?secret=canary']) expect(() => tracker({ endpoint })).toThrow('invalid_endpoint');
  expect(() => tracker({ project: 'mlk_prod_sk_private' })).toThrow('invalid_project');
});
it('blocks unsupported document schemes before URL or DOM collection', async () => {
  vi.stubGlobal('location', new URL('file:///private/example.html')); const instance = tracker(); expect(instance.pageview()).toBeUndefined(); await instance.flush(); expect(fetch).not.toHaveBeenCalled();
});
it('transports diagnostic fragment in dt, never payload or event fingerprint', async () => {
  vi.stubGlobal('location', new URL('https://example.com/#mlk_diag=mlk_prod_dt_00000000000000000000000000000test')); const instance = tracker(); instance.pageview(); await instance.flush();
  const call = vi.mocked(fetch).mock.calls[0]; expect(String(call?.[0])).toContain('dt=mlk_prod_dt_00000000000000000000000000000test'); expect(String(call?.[1]?.body)).not.toContain('mlk_prod_dt_00000000000000000000000000000test');
});
it('keeps 410 stop flag across tracker recreation until the page module is reloaded', async () => {
  vi.stubGlobal('fetch', vi.fn(async () => Response.json({ code: 'project_unavailable' }, { status: 410 })));
  const one = tracker(); const two = tracker({ project: publicId(count).toUpperCase() }); one.track('one'); two.track('two'); await one.flush(); await two.flush(); expect(fetch).toHaveBeenCalledTimes(1);
  one.destroy(); const three = tracker({ project: publicId(count).replace('mlk_prod_pk_', 'mLk_PrOd_pK_') }); expect(three.track('three')).toBeUndefined(); await three.flush(); expect(fetch).toHaveBeenCalledTimes(1);
});

it('stops on 410 headers before the body deadline through the public tracker', async () => {
  vi.useFakeTimers();
  try {
    const notices: Notice[] = [];
    vi.mocked(fetch).mockImplementationOnce(async () => new Response(new ReadableStream(), { status: 410 }));
    const instance = tracker({ onResult: notice => notices.push(notice) });
    const id = instance.track('first'); const pending = instance.flush();
    await vi.advanceTimersByTimeAsync(0);
    expect(instance.track('after_headers')).toBeUndefined();
    expect(notices).toEqual([{ event_id: id, status: 'stopped', code: 'project_unavailable' }]);
    await pending;
    expect(fetch).toHaveBeenCalledTimes(1);
  } finally { vi.useRealTimers(); }
});

it('keeps the original request deadline when 202 headers arrive late through the public tracker', async () => {
  vi.useFakeTimers(); vi.spyOn(Math, 'random').mockReturnValue(0.5);
  try {
    const notices: Notice[] = [];
    vi.mocked(fetch).mockImplementationOnce(async () => {
      await new Promise(resolve => setTimeout(resolve, LIMITS.requestTimeoutMs - 1000));
      return new Response(new ReadableStream(), { status: 202 });
    });
    const instance = tracker({ onResult: notice => notices.push(notice) });
    instance.track('purchase'); let settled = false;
    const pending = instance.flush().then(() => { settled = true; });
    await vi.advanceTimersByTimeAsync(LIMITS.requestTimeoutMs);
    expect(settled).toBe(true);
    await pending;
    expect(notices).toEqual([]);
    expect(fetch).toHaveBeenCalledTimes(1);
    expect(vi.mocked(fetch).mock.calls[0]?.[1]?.signal?.aborted).toBe(true);
  } finally { vi.useRealTimers(); }
});

it.each(NON_RETRY_STATUSES)('honors HTTP %s headers with a hung body through the public tracker', async status => {
  vi.useFakeTimers(); vi.spyOn(Math, 'random').mockReturnValue(0.5);
  try {
    const notices: Notice[] = [];
    const hung = new Response(new ReadableStream({ start(controller) { controller.enqueue(new TextEncoder().encode('{')); } }), { status });
    vi.mocked(fetch).mockImplementationOnce(async () => hung);
    const instance = tracker({ onResult: notice => notices.push(notice) });
    const id = instance.track('first');
    const pending = instance.flush();
    await vi.advanceTimersByTimeAsync(LIMITS.requestTimeoutMs);
    await pending;
    const next = instance.track('next');
    await instance.flush();
    if (status === 410) expect(next).toBeUndefined();
    else expect(next).toBeTypeOf('string');
    expect(notices.filter(notice => notice.event_id === id)).toEqual([{ event_id: id, status: status === 410 ? 'stopped' : 'dropped', code: status === 410 ? 'project_unavailable' : 'request_rejected' }]);
    if (status === 410) {
      expect(instance.track('after_410')).toBeUndefined();
      const recreated = tracker(); expect(recreated.track('recreated')).toBeUndefined();
      await recreated.flush(); await instance.flush();
      await vi.advanceTimersByTimeAsync(1000);
      expect(fetch).toHaveBeenCalledTimes(1);
    } else {
      expect(fetch).toHaveBeenCalledTimes(2);
      expect(JSON.parse(String(vi.mocked(fetch).mock.calls[1]?.[1]?.body)).events.map((event: { name: string }) => event.name)).toEqual(['next']);
    }
  } finally { vi.useRealTimers(); }
});

it.each(['MLK_PROD_PK_00000000000000000000000000TSP03GG', 'mLk_PrOd_pK_00000000000000000000000000tSp03gG'])('accepts ASCII PublicId case variant %s and sends its normalized form', async project => {
  const instance = tracker({ project }); instance.pageview(); await instance.flush();
  expect(new URL(String(vi.mocked(fetch).mock.calls[0]?.[0])).searchParams.get('pid')).toBe(project.toLowerCase());
});
it.each(['mlk_prod_pk_K', 'mlk_prod_pk_123\n'])('rejects non-ASCII or trailing-character public IDs', project => {
  expect(() => tracker({ project })).toThrow('invalid_project');
});

it.each(['manual', 'auto'] as const)('consumes diagnostic fragment before collection in %s mode without an extra SPA event', async mode => {
  const state = { route: 'kept', nested: { value: 1 } };
  history.state = state;
  vi.stubGlobal('location', new URL('https://example.com/path?ref=ad#tab=details&mlk_diag=mlk_prod_dt_00000000000000000000000000000test&anchor=keep%20me'));
  const beforeReplace = vi.spyOn(history, 'replaceState'); const instance = tracker({ mode });
  expect(location.href).toBe('https://example.com/path?ref=ad#tab=details&anchor=keep%20me');
  expect(beforeReplace).toHaveBeenCalledTimes(1); expect(beforeReplace.mock.calls[0]?.[0]).toBe(state);
  await instance.flush(); expect(fetch).toHaveBeenCalledTimes(1);
  const first = JSON.parse(String(vi.mocked(fetch).mock.calls[0]?.[1]?.body)); expect(first.name).toBe('pageview'); expect(first).not.toHaveProperty('events');
  expect(String(vi.mocked(fetch).mock.calls[0]?.[0])).toContain('dt=mlk_prod_dt_00000000000000000000000000000test');
  await instance.flush(); expect(fetch).toHaveBeenCalledTimes(1);
  instance.track('ordinary'); await instance.flush(); expect(String(vi.mocked(fetch).mock.calls[1]?.[0])).not.toContain('dt=');
  expect(JSON.parse(String(vi.mocked(fetch).mock.calls[1]?.[1]?.body)).events[0].name).toBe('ordinary');
});
it('does not bind the consumed fragment token to another tracker created later', async () => {
  vi.stubGlobal('location', new URL('https://example.com/#mlk_diag=mlk_prod_dt_00000000000000000000000000000test'));
  const one = tracker(); const two = tracker(); two.track('ordinary'); await one.flush(); await two.flush();
  expect(String(vi.mocked(fetch).mock.calls[0]?.[0])).toContain('dt='); expect(String(vi.mocked(fetch).mock.calls[1]?.[0])).not.toContain('dt=');
  expect(location.hash).toBe('');
});
it.each(['first-then-second', 'second-then-first'])('restores shared history hooks in %s destruction order and installs cleanly again', async order => {
  const originalPush = history.pushState; const originalReplace = history.replaceState;
  const first = tracker({ mode: 'auto' }); const sharedPush = history.pushState; const sharedReplace = history.replaceState;
  const second = tracker({ mode: 'auto' }); expect(history.pushState).toBe(sharedPush); expect(history.replaceState).toBe(sharedReplace);
  const [early, remaining] = order === 'first-then-second' ? [first, second] : [second, first];
  early.destroy(); expect(history.pushState).toBe(sharedPush); history.pushState({}, '', '/remaining'); await remaining.flush();
  expect(JSON.parse(String(vi.mocked(fetch).mock.calls[0]?.[1]?.body)).events).toHaveLength(2);
  remaining.destroy(); expect(history.pushState).toBe(originalPush); expect(history.replaceState).toBe(originalReplace);
  const fresh = tracker({ mode: 'auto' }); expect(history.pushState).not.toBe(sharedPush); history.pushState({}, '', '/fresh'); await fresh.flush();
  expect(JSON.parse(String(vi.mocked(fetch).mock.calls[1]?.[1]?.body)).events).toHaveLength(2);
  fresh.destroy(); expect(history.pushState).toBe(originalPush); expect(history.replaceState).toBe(originalReplace);
});
it('deactivates a history hook retained inside a later external wrapper', async () => {
  const first = tracker({ mode: 'auto' }); const oldSdkPush = history.pushState;
  const externalPush: History['pushState'] = function (...args) { oldSdkPush.apply(history, args); };
  history.pushState = externalPush; first.destroy(); expect(history.pushState).toBe(externalPush);
  const fresh = tracker({ mode: 'auto' }); history.pushState({}, '', '/once'); await fresh.flush();
  expect(JSON.parse(String(vi.mocked(fetch).mock.calls[0]?.[1]?.body)).events).toHaveLength(2);
  fresh.destroy(); expect(history.pushState).toBe(externalPush);
});

it.each([
  { count: 60, size: 128, succeeds: true, differentProject: false, cap: 'events' },
  { count: 60, size: 800, succeeds: true, differentProject: false, cap: 'bytes' },
  { count: 60, size: 800, succeeds: false, differentProject: false, cap: 'failed beacon bytes' },
  { count: 60, size: 800, succeeds: true, differentProject: true, cap: 'document bytes across projects' },
])('shares pagehide $cap budget across public trackers and accounts for every remainder', async scenario => {
  const notices: Notice[] = [];
  const sendBeacon = vi.fn((_url: string, _body: Blob) => scenario.succeeds);
  vi.stubGlobal('navigator', { sendBeacon });
  const one = tracker({ onResult: notice => notices.push(notice) });
  const two = tracker({ project: scenario.differentProject ? publicId(`other${count}`) : publicId(count).toUpperCase(), onResult: notice => notices.push(notice) });
  const ids = [one, two].flatMap(instance => Array.from({ length: scenario.count }, () => instance.track('pageview', { description: 'product '.repeat(scenario.size / 32), category: 'catalog '.repeat(scenario.size / 32), detail: 'feature '.repeat(scenario.size / 32), label: 'listing '.repeat(scenario.size / 32) })));
  expect(ids.every(id => typeof id === 'string')).toBe(true);
  events.dispatchEvent(new Event('pagehide'));
  events.dispatchEvent(new Event('pagehide'));
  const bodies = await Promise.all(sendBeacon.mock.calls.map(async ([, blob]) => {
    const text = await blob.text(); expect(blob.size).toBe(byteLength(text));
    return { bytes: blob.size, events: (JSON.parse(text) as { events: { event_id: string }[] }).events };
  }));
  const sent = bodies.flatMap(body => body.events);
  expect(bodies.reduce((total, body) => total + body.bytes, 0)).toBeLessThanOrEqual(LIMITS.beaconBytes);
  expect(sent.length).toBeLessThanOrEqual(LIMITS.batchEvents);
  expect(sent.length).toBeGreaterThan(0);
  expect(sendBeacon).toHaveBeenCalledTimes(1);
  if (scenario.cap === 'events') expect(sent).toHaveLength(scenario.count);
  else expect(sent.length).toBeLessThan(LIMITS.batchEvents);
  expect(new Set(sent.map(event => event.event_id)).size).toBe(sent.length);
  expect(notices).toHaveLength(ids.length);
  expect(notices.filter(notice => notice.code === 'pagehide_limit')).toHaveLength(ids.length - sent.length);
  expect(notices.filter(notice => notice.code === (scenario.succeeds ? 'beacon_unconfirmed' : 'beacon_failed'))).toHaveLength(sent.length);
  expect(fetch).not.toHaveBeenCalled();
  events.dispatchEvent(new Event('pageshow'));
  one.track('restored'); two.track('restored');
  events.dispatchEvent(new Event('pagehide'));
  expect(notices).toHaveLength(ids.length + 2);
  expect(sendBeacon).toHaveBeenCalledTimes(2);
  expect(notices.slice(-2).map(notice => notice.code)).toEqual([scenario.succeeds ? 'beacon_unconfirmed' : 'beacon_failed', 'pagehide_limit']);
});

it.each([
  { status: ['accepted'] },
  { status: { toString: 'accepted' } },
  { status: 'rejected', code: ['invalid_payload'] },
  { status: ['duplicate'], code: 'business_key_duplicate' },
])('does not acknowledge non-string status/code $status $code through the public tracker', async invalid => {
  vi.useFakeTimers(); vi.spyOn(Math, 'random').mockReturnValue(0.5);
  try {
    const notices: Notice[] = [];
    vi.stubGlobal('fetch', vi.fn(async (_url, init) => {
      const body = JSON.parse(String(init?.body)) as { events: { event_id: string }[] };
      return Response.json({ results: [{ index: 0, event_id: body.events[0]?.event_id, ...invalid }] }, { status: 202 });
    }));
    const instance = tracker({ onResult: notice => notices.push(notice) });
    instance.track('purchase'); await instance.flush();
    expect(notices).toEqual([]);
    await vi.advanceTimersByTimeAsync(500);
    expect(fetch).toHaveBeenCalledTimes(2);
    expect(vi.mocked(fetch).mock.calls[0]?.[1]?.body).toBe(vi.mocked(fetch).mock.calls[1]?.[1]?.body);
    expect(notices).toEqual([]);
  } finally { vi.useRealTimers(); }
});

it('pins public name and numeric warning boundaries to named limits', async () => {
  const notices: Notice[] = []; const instance = tracker({ onResult: notice => notices.push(notice) });
  expect(instance.track('a'.repeat(LIMITS.eventNameLength))).toBeTypeOf('string');
  expect(instance.track('a'.repeat(LIMITS.eventNameLength + 1))).toBeUndefined();
  expect(instance.track('')).toBeUndefined();
  expect(instance.track('valid\n')).toBeUndefined();
  instance.track('purchase', { small: LIMITS.numericIdentifierWarningThreshold - 1 });
  instance.track('purchase', { large: -LIMITS.numericIdentifierWarningThreshold });
  expect(notices.filter(notice => notice.code === 'invalid_name')).toHaveLength(3);
  expect(notices.filter(notice => notice.code === 'numeric_identifier_warning')).toHaveLength(1);
  await instance.flush();
});

it('does not reopen a pagehide budget when every tracker is destroyed and recreated while hidden', async () => {
  const sendBeacon = vi.fn(() => true); vi.stubGlobal('navigator', { sendBeacon });
  const first = tracker(); first.track('before_hide'); events.dispatchEvent(new Event('pagehide')); first.destroy();
  const replacement = tracker(); expect(replacement.track('while_hidden')).toBeUndefined();
  events.dispatchEvent(new Event('pagehide')); expect(sendBeacon).toHaveBeenCalledTimes(1);
  replacement.destroy();
  events.dispatchEvent(new Event('pageshow'));
  const restored = tracker(); expect(restored.track('after_restore')).toBeTypeOf('string');
  await restored.flush(); expect(fetch).toHaveBeenCalledTimes(1);
});

it.each(['backoff', 'seconds'] as const)('waits for monotonic %s delay despite a forward wall-clock jump', async kind => {
  vi.useFakeTimers({ toFake: ['Date', 'performance', 'setTimeout', 'clearTimeout'] });
  vi.setSystemTime(new Date('2026-11-14T10:00:00Z'));
  vi.spyOn(Math, 'random').mockReturnValue(1);
  try {
    const delay = kind === 'backoff' ? 1000 : 120_000;
    const retryAfter = '120';
    vi.mocked(fetch).mockImplementationOnce(async () => Response.json({ code: 'rate_limited' }, { status: 429, headers: kind === 'backoff' ? {} : { 'Retry-After': retryAfter } }));
    const instance = tracker(); instance.track('purchase'); await instance.flush();
    vi.setSystemTime(Date.now() + delay);
    await instance.flush(); expect(fetch).toHaveBeenCalledTimes(1);
    await vi.advanceTimersByTimeAsync(delay - 1); expect(fetch).toHaveBeenCalledTimes(1);
    await vi.advanceTimersByTimeAsync(1); expect(fetch).toHaveBeenCalledTimes(2);
    expect(vi.mocked(fetch).mock.calls[1]?.[1]?.body).toBe(vi.mocked(fetch).mock.calls[0]?.[1]?.body);
  } finally { vi.useRealTimers(); }
});

it('uses monotonic retry readiness after wall-clock rollback and still expires after device sleep', async () => {
  vi.useFakeTimers({ toFake: ['Date', 'performance', 'setTimeout', 'clearTimeout'] });
  vi.spyOn(Math, 'random').mockReturnValue(1);
  try {
    const notices: Notice[] = [];
    vi.mocked(fetch).mockImplementationOnce(async () => new Response('', { status: 503 }));
    const instance = tracker({ onResult: notice => notices.push(notice) }); instance.track('purchase'); await instance.flush();
    vi.setSystemTime(Date.now() - 3_600_000);
    await vi.advanceTimersByTimeAsync(999); expect(fetch).toHaveBeenCalledTimes(1);
    await vi.advanceTimersByTimeAsync(1); expect(fetch).toHaveBeenCalledTimes(2);
    const expired = instance.track('after_restore');
    vi.setSystemTime(Date.now() + LIMITS.budgetMs); await instance.flush();
    expect(fetch).toHaveBeenCalledTimes(2);
    expect(notices.find(notice => notice.event_id === expired)?.code).toBe('retry_exhausted');
  } finally { vi.useRealTimers(); }
});

it('delivers both events created by expiration callbacks without overlapping requests or losing retries', async () => {
  vi.useFakeTimers({ toFake: ['Date', 'performance', 'setTimeout', 'clearTimeout'] });
  vi.spyOn(Math, 'random').mockReturnValue(0.5);
  try {
    const notices: Notice[] = []; const replacements: (string | undefined)[] = [];
    const callbackFlushes: Promise<void>[] = [];
    let finishFirst: ((response: Response) => void) | undefined;
    vi.mocked(fetch).mockImplementationOnce(() => new Promise(resolve => { finishFirst = resolve; }));
    const instance = tracker({ onResult: notice => {
      notices.push(notice);
      if (notice.code === 'retry_exhausted') {
        replacements.push(instance.track(`replacement_${replacements.length}`));
        callbackFlushes.push(instance.flush());
      }
    } });
    const expired = [instance.track('old_one'), instance.track('old_two')];
    vi.setSystemTime(Date.now() + LIMITS.budgetMs);
    await instance.flush();
    expect(replacements).toHaveLength(2);
    expect(replacements.every(id => typeof id === 'string')).toBe(true);
    expect(fetch).toHaveBeenCalledTimes(1);
    finishFirst?.(new Response('', { status: 503 }));
    await Promise.all(callbackFlushes);
    // The 503 pauses the whole queue: the replacements wait with the retry.
    expect(fetch).toHaveBeenCalledTimes(1);
    await vi.advanceTimersByTimeAsync(500);
    // The retry follows the replacement batch once its response body is read.
    await vi.waitFor(() => { expect(notices.filter(notice => notice.status === 'accepted')).toHaveLength(2); });
    const bodies = vi.mocked(fetch).mock.calls.map(call => String(call[1]?.body));
    expect(bodies).toHaveLength(3);
    expect(bodies.filter(body => body === bodies[0])).toHaveLength(2);
    expect(notices.filter(notice => expired.includes(notice.event_id))).toEqual(expired.map(event_id => ({ event_id, status: 'dropped', code: 'retry_exhausted' })));
    for (const event_id of replacements) expect(notices.filter(notice => notice.event_id === event_id)).toEqual([{ index: 0, event_id, status: 'accepted' }]);
  } finally { vi.useRealTimers(); }
});

it.each(['hidden', 'restored', 'destroyed'])('rechecks the %s lifecycle after public expiration callbacks', async lifecycle => {
  vi.useFakeTimers({ toFake: ['Date', 'performance', 'setTimeout', 'clearTimeout'] });
  try {
    let replacement: string | undefined;
    const instance = tracker({ onResult: notice => {
      if (notice.code !== 'retry_exhausted') return;
      if (lifecycle === 'destroyed') instance.destroy();
      else {
        events.dispatchEvent(new Event('pagehide'));
        if (lifecycle === 'restored') events.dispatchEvent(new Event('pageshow'));
      }
      replacement = instance.track('after_callback');
    } });
    instance.track('old'); vi.setSystemTime(Date.now() + LIMITS.budgetMs);
    await instance.flush();
    expect(fetch).not.toHaveBeenCalled();
    if (lifecycle === 'restored') {
      expect(replacement).toBeTypeOf('string');
      await instance.flush(); expect(fetch).toHaveBeenCalledTimes(1);
    } else expect(replacement).toBeUndefined();
  } finally { vi.useRealTimers(); }
});

it.each([
  { label: '64KB slug without at-sign', segment: 'a'.repeat(65_536), cleaned: ':redacted' },
  { label: '64KB slug with at-sign but no email domain', segment: `${'a'.repeat(65_536)}@catalog`, cleaned: ':truncated' },
  { label: '64KB email', segment: `${'a'.repeat(65_536)}@example.com`, cleaned: ':redacted' },
  { label: 'email with two astral domain characters', segment: 'catalog@example.😀😀', cleaned: ':redacted' },
  { label: 'non-email with one astral domain character', segment: 'catalog@example.😀', cleaned: 'catalog@example.%F0%9F%98%80' },
])('bounds public pageview email cleanup of $label without changing the cleaned URL', async scenario => {
  vi.stubGlobal('location', new URL(`https://example.com/catalog/${scenario.segment}`));
  const instance = tracker(); const started = performance.now();
  expect(instance.pageview()).toBeTypeOf('string');
  const elapsed = performance.now() - started;
  await instance.flush();
  expect(JSON.parse(String(vi.mocked(fetch).mock.calls[0]?.[1]?.body)).events[0].url).toBe(`https://example.com/catalog/${scenario.cleaned}`);
  expect(elapsed, `public pageview cleanup took ${elapsed.toFixed(2)}ms`).toBeLessThan(LINEAR_BOUND_MS);
});

it.each([
  { label: 'repeated JWT prefixes without dots', segment: 'eyJ'.repeat(21_845), cleaned: ':truncated' },
  { label: 'repeated JWT prefixes with one dot', segment: `${'eyJ'.repeat(21_845)}.a`, cleaned: ':truncated' },
  { label: 'JWT suffix with empty signature', segment: 'catalog-eyJaaaaa.a.', cleaned: ':redacted' },
  { label: 'invalid JWT second segment', segment: 'catalog-eyJaaaaa.a!b.', cleaned: 'catalog-eyJaaaaa.a!b.' },
])('bounds public pageview JWT cleanup of $label without changing the cleaned URL', async scenario => {
  vi.stubGlobal('location', new URL(`https://example.com/catalog/${scenario.segment}`));
  const instance = tracker(); const started = performance.now();
  expect(instance.pageview()).toBeTypeOf('string');
  const elapsed = performance.now() - started;
  await instance.flush();
  expect(JSON.parse(String(vi.mocked(fetch).mock.calls[0]?.[1]?.body)).events[0].url).toBe(`https://example.com/catalog/${scenario.cleaned}`);
  expect(elapsed, `public pageview cleanup took ${elapsed.toFixed(2)}ms`).toBeLessThan(LINEAR_BOUND_MS);
});

it.each([
  { label: 'phone', segment: `${'1-'.repeat(1600)}1`, cleaned: ':redacted' },
  { label: 'embedded non-card series', segment: `catalog-${'1-'.repeat(1600)}1-item`, cleaned: ':truncated' },
  { label: 'card beyond long series', segment: `catalog-${'1-'.repeat(1600)}1-item-4111-1111-1111-1111`, cleaned: ':redacted' },
])('bounds public pageview cleanup of $label without changing the cleaned URL', async scenario => {
  vi.stubGlobal('location', new URL(`https://example.com/p/${scenario.segment}`));
  const instance = tracker(); const started = performance.now();
  expect(instance.pageview()).toBeTypeOf('string');
  const elapsed = performance.now() - started;
  await instance.flush();
  expect(JSON.parse(String(vi.mocked(fetch).mock.calls[0]?.[1]?.body)).events[0].url).toBe(`https://example.com/p/${scenario.cleaned}`);
  expect(elapsed).toBeLessThan(LINEAR_BOUND_MS);
});

it.each([
  { route: 'invalid_name', status: 'dropped', code: 'invalid_name' },
  { route: 'invalid_event', status: 'dropped', code: 'invalid_event' },
  { route: 'warning', status: 'warning', code: 'numeric_identifier_warning' },
  { route: 'accepted', status: 'accepted' },
  { route: 'duplicate', status: 'duplicate' },
  { route: 'conflict', status: 'conflict', code: 'event_conflict' },
  { route: 'rejected', status: 'rejected', code: 'invalid_payload' },
  { route: 'request_rejected', status: 'dropped', code: 'request_rejected' },
  { route: 'diagnostic', status: 'dropped', code: 'diagnostic_token_invalid' },
  { route: 'retry_exhausted', status: 'dropped', code: 'retry_exhausted' },
  { route: 'queue_full', status: 'dropped', code: 'queue_full' },
  { route: 'destroyed', status: 'stopped', code: 'destroyed' },
  { route: 'project_unavailable', status: 'stopped', code: 'project_unavailable' },
  { route: 'quota_exceeded', status: 'stopped', code: 'quota_exceeded' },
  { route: 'beacon_unconfirmed', status: 'dropped', code: 'beacon_unconfirmed' },
  { route: 'beacon_failed', status: 'dropped', code: 'beacon_failed' },
  { route: 'diagnostic_discarded', status: 'dropped', code: 'diagnostic_discarded' },
])('contains async onResult rejection on the public $route route', async scenario => {
  const unhandled: unknown[] = [];
  const onUnhandled = (reason: unknown): void => { unhandled.push(reason); };
  const warn = vi.spyOn(console, 'warn').mockImplementation(() => {});
  const rejected = vi.fn();
  const onResult = async (notice: Notice): Promise<void> => {
    if (notice.status === scenario.status && notice.code === scenario.code) {
      rejected(); throw new Error('callback-private-canary');
    }
  };
  process.on('unhandledRejection', onUnhandled);
  try {
    if (scenario.route === 'diagnostic' || scenario.route === 'diagnostic_discarded') vi.stubGlobal('location', new URL('https://example.com/#mlk_diag=mlk_prod_dt_00000000000000000000000000000test'));
    if (['duplicate', 'conflict', 'rejected'].includes(scenario.route)) vi.mocked(fetch).mockImplementationOnce(async (_url, init) => {
      const body = JSON.parse(String(init?.body)) as { events: { event_id: string }[] };
      return Response.json({ results: [{ index: 0, event_id: body.events[0]?.event_id, status: scenario.route, ...(scenario.code ? { code: scenario.code } : {}) }] }, { status: 202 });
    });
    const status = scenario.route === 'project_unavailable' ? 410 : scenario.route === 'quota_exceeded' || scenario.route === 'retry_exhausted' ? 429 : 400;
    if (['project_unavailable', 'quota_exceeded', 'retry_exhausted', 'request_rejected', 'diagnostic'].includes(scenario.route)) vi.mocked(fetch).mockImplementationOnce(async () => scenario.route === 'retry_exhausted' ? exhaustingRetry(scenario.route) : Response.json({ code: scenario.route === 'diagnostic' ? 'diagnostic_token_invalid' : scenario.route }, { status, headers: { 'Retry-After': '300' } }));
    const instance = tracker({ onResult, debug: true });
    if (scenario.route === 'invalid_name') instance.track('bad name');
    else if (scenario.route === 'invalid_event') instance.track('purchase', { price: NaN });
    else if (scenario.route === 'warning') instance.track('purchase', { seats: LIMITS.numericIdentifierWarningThreshold });
    else if (scenario.route === 'queue_full') for (let index = 0; index <= LIMITS.queueEvents; index += 1) instance.track('purchase');
    else if (!['diagnostic', 'diagnostic_discarded'].includes(scenario.route)) instance.track('purchase');
    if (scenario.route.startsWith('beacon_') || scenario.route === 'diagnostic_discarded') {
      vi.stubGlobal('navigator', { sendBeacon: vi.fn(() => scenario.route !== 'beacon_failed') });
      events.dispatchEvent(new Event('pagehide'));
    } else if (!['invalid_name', 'invalid_event', 'warning', 'queue_full', 'destroyed'].includes(scenario.route)) await instance.flush();
    instance.destroy();
    await setImmediate();
    expect(rejected).toHaveBeenCalled();
    expect(unhandled).toEqual([]);
    expect(JSON.stringify(warn.mock.calls)).not.toContain('callback-private-canary');
  } finally { process.off('unhandledRejection', onUnhandled); }
});

it('assimilates rejected callback thenables on validation and delivery routes', async () => {
  const unhandled: unknown[] = [];
  const onUnhandled = (reason: unknown): void => { unhandled.push(reason); };
  const then = vi.fn((_resolve: unknown, reject: (reason: unknown) => void) => { reject(new Error('thenable-private-canary')); });
  process.on('unhandledRejection', onUnhandled);
  try {
    const instance = tracker({ onResult: () => ({ then }) });
    instance.track('bad name'); instance.track('purchase'); await instance.flush(); instance.destroy();
    await setImmediate();
    expect(then).toHaveBeenCalledTimes(2);
    expect(unhandled).toEqual([]);
  } finally { process.off('unhandledRejection', onUnhandled); }
});

it('commits accepted 100 before callback pagehide delivers only event 101', async () => {
  const notices: Notice[] = []; let hidden = false;
  const sendBeacon = vi.fn(() => true); vi.stubGlobal('navigator', { sendBeacon });
  const instance = tracker({ onResult: notice => { notices.push(notice); if (notice.status === 'accepted' && !hidden) { hidden = true; events.dispatchEvent(new Event('pagehide')); } } });
  const ids = Array.from({ length: 101 }, () => instance.track('purchase'));
  await instance.flush();
  expect(sendBeacon).toHaveBeenCalledTimes(1);
  const blob = sendBeacon.mock.calls[0]?.[1] as unknown as Blob;
  expect((JSON.parse(await blob.text()) as { events: { event_id: string }[] }).events.map(event => event.event_id)).toEqual([ids[100]]);
  expect(notices.filter(notice => notice.status === 'accepted')).toHaveLength(100);
  expect(notices).toHaveLength(101);
  expect(notices.filter(notice => notice.event_id === ids[100])).toEqual([{ event_id: ids[100], status: 'dropped', code: 'beacon_unconfirmed' }]);
});

it.each(['accepted', 'duplicate', 'conflict', 'rejected', 'request_rejected', 'retry_exhausted'])('commits public %s results before callback destroy', async route => {
  const notices: Notice[] = []; let destroyed = false;
  vi.mocked(fetch).mockImplementationOnce(async (_url, init) => {
    if (route === 'request_rejected') return new Response('', { status: 403 });
    if (route === 'retry_exhausted') return exhaustingRetry();
    const body = JSON.parse(String(init?.body)) as { events: { event_id: string }[] };
    return Response.json({ results: body.events.map((event, index) => ({ index, event_id: event.event_id, status: route, ...(route === 'conflict' ? { code: 'event_conflict' } : route === 'rejected' ? { code: 'invalid_payload' } : {}) })) }, { status: 202 });
  });
  const instance = tracker({ onResult: notice => { notices.push(notice); if (!destroyed) { destroyed = true; instance.destroy(); } } });
  const ids = [instance.track('first'), instance.track('second')]; await instance.flush();
  expect(notices).toHaveLength(2);
  expect(notices.map(notice => notice.event_id)).toEqual(ids);
  expect(notices.every(notice => notice.status !== 'stopped')).toBe(true);
});

it.each([{ status: 410, code: 'project_unavailable' }, { status: 429, code: 'quota_exceeded' }])('commits all project state before $code callback reentry', async failure => {
  vi.mocked(fetch).mockImplementationOnce(async () => Response.json({ code: failure.code }, { status: failure.status }));
  const notices: Notice[] = []; const flushes: Promise<void>[] = []; const created: (string | undefined)[] = [];
  let reentered = false;
  const one = tracker({ onResult: notice => {
    notices.push(notice);
    if (notice.status === 'stopped' && !reentered) {
      reentered = true; flushes.push(two.flush());
      const fresh = tracker(); created.push(fresh.track('fresh')); flushes.push(fresh.flush());
      created.push(one.track('same')); flushes.push(one.flush());
    }
  } });
  const two = tracker(); one.track('one'); two.track('two'); await one.flush(); await Promise.all(flushes);
  expect(created).toEqual([undefined, undefined]); expect(fetch).toHaveBeenCalledTimes(1); expect(notices).toHaveLength(1);
});

it('commits a warning event before warning callback flush and destroy', async () => {
  const notices: Notice[] = []; const flushes: Promise<void>[] = [];
  const instance = tracker({ onResult: notice => { notices.push(notice); if (notice.status === 'warning') { flushes.push(instance.flush()); instance.destroy(); } } });
  const id = instance.track('purchase', { seats: LIMITS.numericIdentifierWarningThreshold });
  await Promise.all(flushes);
  expect(id).toBeTypeOf('string'); expect(fetch).toHaveBeenCalledTimes(1);
  expect(notices.filter(notice => notice.event_id === id).map(notice => notice.status)).toEqual(['warning', 'stopped']);
});

it('commits every sibling hidden before sendBeacon wrapper reentry', async () => {
  const one = tracker(); const two = tracker(); one.track('one'); two.track('two');
  let tracked: string | undefined = 'not called';
  const sendBeacon = vi.fn(() => { tracked = two.track('escape'); void two.flush(); return true; });
  vi.stubGlobal('navigator', { sendBeacon }); events.dispatchEvent(new Event('pagehide'));
  expect(tracked).toBeUndefined(); expect(fetch).not.toHaveBeenCalled(); expect(sendBeacon).toHaveBeenCalledTimes(1);
});

it.each(['invalid_name', 'invalid_event', 'queue_full', 'warning', 'diagnostic', 'diagnostic_discarded', 'beacon_failed', 'beacon_unconfirmed'])('contains public %s callback lifecycle reentry with exactly one original outcome', async route => {
  if (route === 'diagnostic' || route === 'diagnostic_discarded') vi.stubGlobal('location', new URL('https://example.com/#mlk_diag=mlk_prod_dt_00000000000000000000000000000test'));
  if (route === 'diagnostic') vi.mocked(fetch).mockImplementationOnce(async () => Response.json({ code: 'diagnostic_token_invalid' }, { status: 400 }));
  const notices: Notice[] = []; let reentered = false;
  const instance = tracker({ onResult: notice => {
    notices.push(notice);
    const code = route === 'warning' ? 'numeric_identifier_warning' : route === 'diagnostic' ? 'diagnostic_token_invalid' : route;
    if (notice.code !== code || reentered) return;
    reentered = true;
    instance.track('replacement'); void instance.flush();
    events.dispatchEvent(new Event('pagehide')); events.dispatchEvent(new Event('pageshow'));
    instance.destroy();
  } });
  let original: string | undefined;
  if (route === 'invalid_name') instance.track('bad name');
  else if (route === 'invalid_event') instance.track('purchase', { price: NaN });
  else if (route === 'queue_full') for (let index = 0; index <= LIMITS.queueEvents; index += 1) instance.track('purchase');
  else if (route === 'warning') original = instance.track('purchase', { seats: LIMITS.numericIdentifierWarningThreshold });
  else if (route === 'diagnostic') await instance.flush();
  else {
    vi.stubGlobal('navigator', { sendBeacon: vi.fn(() => route !== 'beacon_failed') });
    if (route !== 'diagnostic_discarded') original = instance.track('purchase');
    events.dispatchEvent(new Event('pagehide'));
  }
  await Promise.resolve(); await Promise.resolve();
  expect(reentered).toBe(true);
  if (original) {
    const outcomes = notices.filter(notice => notice.event_id === original && notice.status !== 'warning');
    expect(outcomes).toHaveLength(1);
  }
  expect(instance.track('after_destroy')).toBeUndefined();
});

it.each([{ status: 410, code: 'project_unavailable' }, { status: 429, code: 'quota_exceeded' }])('commits registry and all sibling stops before $code abort listener reentry', async failure => {
  const flushes: Promise<void>[] = []; const tracked: (string | undefined)[] = [];
  vi.mocked(fetch).mockImplementationOnce(async (_url, init) => {
    init?.signal?.addEventListener('abort', () => {
      tracked.push(two.track('sibling')); flushes.push(two.flush());
      const fresh = tracker(); tracked.push(fresh.track('new')); flushes.push(fresh.flush());
    });
    return Response.json({ code: failure.code }, { status: failure.status });
  });
  const one = tracker(); const two = tracker(); one.track('one'); two.track('two');
  await one.flush(); await Promise.all(flushes);
  expect(tracked).toEqual([undefined, undefined]); expect(fetch).toHaveBeenCalledTimes(1);
});

it.each(['fetch', 'json', 'retry_header', 'debug_header', 'debug_warn'])('guards request ownership during %s wrapper lifecycle reentry', async boundary => {
  const notices: Notice[] = []; let reentered = false; const flushes: Promise<void>[] = [];
  const reenter = (): void => {
    if (reentered) return; reentered = true;
    events.dispatchEvent(new Event('pagehide')); events.dispatchEvent(new Event('pageshow'));
    instance.track('replacement'); flushes.push(instance.flush());
  };
  vi.stubGlobal('navigator', { sendBeacon: vi.fn(() => true) });
  vi.spyOn(console, 'warn').mockImplementation(() => { if (boundary === 'debug_warn') reenter(); });
  const originalFetch = fetch;
  vi.mocked(fetch).mockImplementationOnce(async (url, init) => {
    if (boundary === 'fetch') reenter();
    const body = JSON.parse(String(init?.body)) as { events: { event_id: string }[] };
    const response = boundary === 'retry_header' ? new Response('', { status: 503 }) : Response.json({ results: body.events.map((event, index) => ({ index, event_id: event.event_id, status: 'accepted' })) }, { status: 202, headers: { 'X-Request-Id': '12345678-1234-1234-1234-123456789abc' } });
    if (boundary === 'json') { const json = response.json.bind(response); vi.spyOn(response, 'json').mockImplementation(() => { reenter(); return json(); }); }
    if (boundary === 'retry_header' || boundary === 'debug_header') { const get = response.headers.get.bind(response.headers); vi.spyOn(response.headers, 'get').mockImplementation(name => { reenter(); return get(name); }); }
    return response;
  });
  const instance = tracker({ debug: true, onResult: notice => notices.push(notice) });
  const first = instance.track('original'); await instance.flush(); await Promise.all(flushes); await instance.flush();
  expect(reentered).toBe(true); expect(originalFetch).toHaveBeenCalledTimes(2);
  expect(notices.filter(notice => notice.event_id === first)).toHaveLength(1);
  expect(notices.filter(notice => notice.status === 'accepted')).toHaveLength(boundary.startsWith('debug') ? 2 : 1);
});

it('commits hide budgets before beacon wrapper pageshow creates a new hide epoch', async () => {
  const notices: Notice[] = []; const one = tracker({ onResult: notice => notices.push(notice) }); const two = tracker({ onResult: notice => notices.push(notice) });
  const original = [one.track('one'), two.track('two')]; let restored: string | undefined; let reentered = false;
  const sendBeacon = vi.fn((_url: string, _body: Blob) => {
    if (!reentered) { reentered = true; events.dispatchEvent(new Event('pageshow')); restored = two.track('restored'); events.dispatchEvent(new Event('pagehide')); }
    return true;
  });
  vi.stubGlobal('navigator', { sendBeacon }); events.dispatchEvent(new Event('pagehide'));
  const ids = (await Promise.all(sendBeacon.mock.calls.map(async ([, body]) => JSON.parse(await body.text()) as { events: { event_id: string }[] }))).flatMap(body => body.events.map(event => event.event_id));
  expect(ids).toEqual([original[0], restored]); expect(new Set(ids).size).toBe(2); expect(fetch).not.toHaveBeenCalled();
  for (const id of [...original, restored]) expect(notices.filter(notice => notice.event_id === id)).toHaveLength(1);
});

it('contains a beacon wrapper rejected thenable and throwing debug sink after committing outcomes', async () => {
  const unhandled: unknown[] = []; const listener = (reason: unknown): void => { unhandled.push(reason); };
  process.on('unhandledRejection', listener);
  try {
    vi.stubGlobal('navigator', { sendBeacon: () => Promise.reject(new Error('beacon-private-canary')) });
    const notices: Notice[] = []; const instance = tracker({ onResult: notice => notices.push(notice) }); const id = instance.track('purchase');
    events.dispatchEvent(new Event('pagehide')); await setImmediate();
    expect(notices).toEqual([{ event_id: id, status: 'dropped', code: 'beacon_failed' }]); expect(unhandled).toEqual([]);
  } finally { process.off('unhandledRejection', listener); }
});

it('commits timer ownership before setTimeout wrapper lifecycle reentry', async () => {
  const nativeSetTimeout = globalThis.setTimeout;
  let reentered = false; const notices: Notice[] = [];
  const instance = tracker({ onResult: notice => notices.push(notice) });
  vi.spyOn(globalThis, 'setTimeout').mockImplementation(((callback: () => void, delay?: number) => {
    if (!reentered) {
      reentered = true; events.dispatchEvent(new Event('pagehide')); events.dispatchEvent(new Event('pageshow'));
      instance.track('replacement');
    }
    return nativeSetTimeout(callback, delay);
  }) as typeof setTimeout);
  vi.stubGlobal('navigator', { sendBeacon: vi.fn(() => true) });
  const original = instance.track('purchase'); await instance.flush();
  expect(reentered).toBe(true); expect(fetch).toHaveBeenCalledTimes(1);
  expect(notices.filter(notice => notice.event_id === original).map(notice => notice.code)).toEqual(['beacon_unconfirmed']);
  expect(notices.filter(notice => notice.status === 'accepted')).toHaveLength(1);
});

it('commits timer cancellation before clearTimeout wrapper destroys the tracker', async () => {
  const nativeClearTimeout = globalThis.clearTimeout; let reentered = false;
  const instance = tracker(); instance.track('purchase');
  vi.spyOn(globalThis, 'clearTimeout').mockImplementation(timer => {
    if (!reentered) { reentered = true; instance.destroy(); }
    nativeClearTimeout(timer);
  });
  await instance.flush();
  expect(reentered).toBe(true); expect(fetch).not.toHaveBeenCalled(); expect(instance.track('after')).toBeUndefined();
});

it('snapshots history subscriptions before an overflow callback replaces the original tracker', async () => {
  let fresh: Tracker | undefined; let first: Tracker;
  // `let`: the callback may run before the assignment completes.
  // eslint-disable-next-line prefer-const
  first = tracker({ mode: 'auto', onResult: notice => { if (notice.code === 'queue_full' && !fresh) { fresh = tracker({ mode: 'auto' }); first.destroy(); } } });
  const second = tracker({ mode: 'auto' });
  for (let index = 1; index < LIMITS.queueEvents; index += 1) first.track('purchase');
  history.pushState({}, '', '/next'); await second.flush(); await fresh?.flush();
  expect(vi.mocked(fetch).mock.calls.map(([, init]) => (JSON.parse(String(init?.body)) as { events: unknown[] }).events.length)).toEqual([2, 1]);
});

it('preserves native history errors and leaves the next successful navigation usable', async () => {
  const move = history.pushState; let fail = true;
  history.pushState = (...args) => { if (fail) throw new Error('native_history_failure'); move(...args); };
  const instance = tracker({ mode: 'auto' }); expect(() => history.pushState({}, '', '/fails')).toThrow('native_history_failure');
  fail = false; history.pushState({}, '', '/success'); await instance.flush();
  expect((JSON.parse(String(vi.mocked(fetch).mock.calls[0]?.[1]?.body)) as { events: unknown[] }).events).toHaveLength(2);
});

it('consumes a diagnostic fragment once during replaceState wrapper tracker creation', async () => {
  vi.stubGlobal('location', new URL('https://example.com/#mlk_diag=mlk_prod_dt_00000000000000000000000000000test'));
  const replace = history.replaceState; let fresh: Tracker | undefined; let reentered = false;
  history.replaceState = (...args) => { if (!reentered) { reentered = true; fresh = tracker(); } replace(...args); };
  const instance = tracker(); await instance.flush(); await fresh?.flush();
  expect(reentered).toBe(true); expect(fetch).toHaveBeenCalledTimes(1); expect(String(vi.mocked(fetch).mock.calls[0]?.[0])).toContain('dt=');
});

it('contains asynchronous random-provider failure before enqueue and allows callback destroy', async () => {
  const notices: Notice[] = []; let instance: Tracker;
  vi.stubGlobal('crypto', { getRandomValues: () => Promise.reject(new Error('random-private-canary')) });
  // `let`: the callback may run before the assignment completes.
  // eslint-disable-next-line prefer-const
  instance = tracker({ onResult: notice => { notices.push(notice); instance.destroy(); } });
  expect(instance.track('purchase')).toBeUndefined(); await setImmediate();
  expect(notices).toEqual([{ status: 'dropped', code: 'invalid_event' }]); expect(fetch).not.toHaveBeenCalled();
});

it('reads an external callback then getter once and contains its rejection', async () => {
  const reads = vi.fn();
  const instance = tracker({ onResult: () => Object.defineProperty({}, 'then', { get: () => { reads(); return (_resolve: unknown, reject: (reason: unknown) => void) => reject(new Error('private-canary')); } }) });
  instance.track('purchase'); await instance.flush(); await setImmediate();
  expect(reads).toHaveBeenCalledTimes(1);
});

it('contains synchronous debug sink failure after committed terminal state', async () => {
  vi.spyOn(console, 'warn').mockImplementation(() => { throw new Error('debug-private-canary'); });
  vi.mocked(fetch).mockImplementationOnce(async () => new Response('', { status: 410, headers: { 'X-Request-Id': '12345678-1234-1234-1234-123456789abc' } }));
  const notices: Notice[] = []; const instance = tracker({ debug: true, onResult: notice => notices.push(notice) });
  instance.track('purchase'); await expect(instance.flush()).resolves.toBeUndefined();
  expect(instance.track('after')).toBeUndefined(); expect(notices).toHaveLength(1); expect(fetch).toHaveBeenCalledTimes(1);
});

it.each([{ status: 410, code: 'project_unavailable' }, { status: 429, code: 'quota_exceeded' }])('makes zero sibling fetches from the first $code notice', async failure => {
  let callbackFlush: Promise<void> | undefined;
  vi.mocked(fetch).mockImplementationOnce(async () => Response.json({ code: failure.code }, { status: failure.status }));
  const one = tracker({ onResult: notice => { if (notice.status === 'stopped') callbackFlush = two.flush(); } });
  const two = tracker(); one.track('one'); two.track('two'); await one.flush(); await callbackFlush;
  expect(fetch).toHaveBeenCalledTimes(1);
});

it.each(['accepted', 'duplicate', 'conflict', 'rejected', 'request_rejected', 'retry_exhausted'])('keeps committed %s notice order while callback starts another request', async route => {
  const notices: Notice[] = []; let replacement: string | undefined; let reentered = false; const flushes: Promise<void>[] = [];
  vi.mocked(fetch).mockImplementationOnce(async (_url, init) => {
    if (route === 'request_rejected') return new Response('', { status: 403 });
    if (route === 'retry_exhausted') return exhaustingRetry();
    return Response.json({ results: (JSON.parse(String(init?.body)) as { events: { event_id: string }[] }).events.map((event, index) => ({ index, event_id: event.event_id, status: route, ...(route === 'conflict' ? { code: 'event_conflict' } : route === 'rejected' ? { code: 'invalid_payload' } : {}) })) }, { status: 202 });
  });
  const instance = tracker({ onResult: notice => { notices.push(notice); if (!reentered) { reentered = true; replacement = instance.track('replacement'); flushes.push(instance.flush()); } } });
  const original = [instance.track('one'), instance.track('two')]; await instance.flush(); await Promise.all(flushes);
  if (route === 'retry_exhausted') {
    // Retry-After 300 pauses the queue: the replacement waits, nothing is sent.
    expect(fetch).toHaveBeenCalledTimes(1); expect(notices.map(notice => notice.event_id)).toEqual(original);
    return;
  }
  expect(fetch).toHaveBeenCalledTimes(2); expect(notices.map(notice => notice.event_id)).toEqual([...original, replacement]);
  expect(notices.at(-1)?.status).toBe('accepted');
});

it('commits history subscriptions before addEventListener wrapper creates another tracker', async () => {
  const add = globalThis.addEventListener; let fresh: Tracker | undefined; let reentered = false;
  vi.spyOn(globalThis, 'addEventListener').mockImplementation((type, listener, options) => {
    if (type === 'popstate' && !reentered) { reentered = true; fresh = tracker({ mode: 'auto' }); }
    add(type, listener, options);
  });
  const instance = tracker({ mode: 'auto' }); history.pushState({}, '', '/next');
  await instance.flush(); await fresh?.flush();
  expect(reentered).toBe(true);
  expect(vi.mocked(fetch).mock.calls.map(([, init]) => (JSON.parse(String(init?.body)) as { events: unknown[] }).events.length)).toEqual([2, 2]);
});

it('commits history restoration before removeEventListener wrapper recreates the hook', async () => {
  const originalPush = history.pushState; const originalReplace = history.replaceState;
  const instance = tracker({ mode: 'auto' }); const remove = globalThis.removeEventListener;
  let fresh: Tracker | undefined; let reentered = false;
  vi.spyOn(globalThis, 'removeEventListener').mockImplementation((type, listener, options) => {
    if (type === 'popstate' && !reentered) { reentered = true; fresh = tracker({ mode: 'auto' }); }
    remove(type, listener, options);
  });
  instance.destroy(); history.pushState({}, '', '/next'); await fresh?.flush();
  expect(reentered).toBe(true); expect(fetch).toHaveBeenCalledTimes(1);
  expect((JSON.parse(String(vi.mocked(fetch).mock.calls[0]?.[1]?.body)) as { events: unknown[] }).events).toHaveLength(2);
  fresh?.destroy(); expect(history.pushState).toBe(originalPush); expect(history.replaceState).toBe(originalReplace);
});

it('rechecks request ownership after a response deadline timer wrapper destroys the tracker', async () => {
  const nativeSet = globalThis.setTimeout; let deadlines = 0;
  const response = Response.json({ results: [] }, { status: 202 }); const json = vi.spyOn(response, 'json');
  vi.mocked(fetch).mockImplementationOnce(async () => response);
  const instance = tracker(); instance.track('purchase');
  vi.spyOn(globalThis, 'setTimeout').mockImplementation(((callback: () => void, delay?: number) => {
    if ((delay ?? 0) > LIMITS.requestTimeoutMs - 1000 && ++deadlines === 2) instance.destroy();
    return nativeSet(callback, delay);
  }) as typeof setTimeout);
  await instance.flush(); expect(deadlines).toBe(2); expect(json).not.toHaveBeenCalled(); expect(fetch).toHaveBeenCalledTimes(1);
});

it('commits a numeric warning before the enqueue timer wrapper destroys the tracker', () => {
  const notices: Notice[] = []; const nativeSet = globalThis.setTimeout; let reentered = false;
  const instance = tracker({ onResult: notice => notices.push(notice) });
  vi.spyOn(globalThis, 'setTimeout').mockImplementation(((callback: () => void, delay?: number) => {
    if (!reentered) { reentered = true; instance.destroy(); }
    return nativeSet(callback, delay);
  }) as typeof setTimeout);
  const id = instance.track('purchase', { seats: LIMITS.numericIdentifierWarningThreshold });
  expect(id).toBeTypeOf('string');
  expect(notices.map(notice => [notice.event_id, notice.status])).toEqual([[id, 'warning'], [id, 'stopped']]);
  expect(fetch).not.toHaveBeenCalled();
});

it('retains the active batch until a retry jitter wrapper finishes reentry', async () => {
  const notices: Notice[] = []; const instance = tracker({ onResult: notice => notices.push(notice) });
  vi.mocked(fetch).mockImplementationOnce(async () => new Response('', { status: 503 }));
  const original = instance.track('purchase'); vi.spyOn(Math, 'random').mockImplementation(() => { instance.destroy(); return 0.5; });
  await instance.flush(); await instance.flush();
  expect(notices).toEqual([{ event_id: original, status: 'stopped', code: 'destroyed' }]); expect(fetch).toHaveBeenCalledTimes(1);
});
