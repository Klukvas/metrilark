import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { setImmediate } from 'node:timers/promises';
import type { createTracker as createTrackerType, Tracker } from '../src/index';
import type { ClientEvent, Notice } from '../src/types';
import { publicId } from './ids';

let createTracker: typeof createTrackerType;
let events: EventTarget;
const trackers: Tracker[] = [];
beforeEach(async () => {
  vi.resetModules();
  ({ createTracker } = await import('../src/index'));
  events = new EventTarget();
  vi.stubGlobal('location', new URL('https://example.com/catalog'));
  vi.stubGlobal('document', { referrer: '', visibilityState: 'visible', addEventListener: events.addEventListener.bind(events), removeEventListener: events.removeEventListener.bind(events) });
  const move = (_data: unknown, _unused: string, url?: string | URL | null): void => { if (url) vi.stubGlobal('location', new URL(url, location.href)); };
  vi.stubGlobal('history', { pushState: move, replaceState: move });
  vi.stubGlobal('addEventListener', events.addEventListener.bind(events));
  vi.stubGlobal('removeEventListener', events.removeEventListener.bind(events));
  vi.stubGlobal('navigator', { sendBeacon: vi.fn((_url: string, _body: Blob) => true) });
  vi.stubGlobal('fetch', vi.fn(async (_url, init) => Response.json({ results: (JSON.parse(String(init?.body)) as { events: ClientEvent[] }).events.map((event, index) => ({ index, event_id: event.event_id, status: 'accepted' })) }, { status: 202 })));
});
afterEach(() => { trackers.forEach(instance => instance.destroy()); trackers.length = 0; vi.restoreAllMocks(); vi.unstubAllGlobals(); vi.useRealTimers(); });
const tracker = (options: Partial<Parameters<typeof createTracker>[0]> = {}): Tracker => {
  const instance = createTracker({ project: publicId('navigation'), endpoint: 'https://ingest.example/v1/events', mode: 'manual', ...options });
  trackers.push(instance); return instance;
};
const sent = (call: number): ClientEvent[] => (JSON.parse(String(vi.mocked(fetch).mock.calls[call]?.[1]?.body)) as { events: ClientEvent[] }).events;
const navigate = (method: string, path: string): void => {
  if (method === 'popstate') { vi.stubGlobal('location', new URL(path, location.href)); events.dispatchEvent(new Event('popstate')); }
  else if (method === 'pushState') history.pushState({}, '', path);
  else history.replaceState({}, '', path);
};

it.each(['pushState', 'replaceState', 'popstate'])('snapshots each %s URL, referrer and time before delayed callback delivery', async method => {
  vi.useFakeTimers({ toFake: ['Date'] });
  vi.setSystemTime(new Date('2026-01-01T00:00:00.000Z'));
  const notices: Notice[] = []; let transitions = 0;
  const instance = tracker({ mode: 'auto', onResult: notice => {
    notices.push(notice);
    if (notice.status !== 'accepted' || transitions >= 2) return;
    transitions += 1;
    vi.setSystemTime(new Date(transitions === 1 ? '2026-01-01T00:00:01.000Z' : '2026-01-01T00:00:02.000Z'));
    Object.assign(document, { referrer: transitions === 1 ? 'https://first.example/path?email=private' : 'https://second.example/path?email=private' });
    navigate(method, transitions === 1 ? '/first?email=private' : '/second?email=private');
  } });
  const purchase = instance.track('purchase'); await instance.flush();
  expect(notices.map(notice => notice.event_id)).toEqual([sent(0)[0]?.event_id, purchase]);
  await instance.flush();
  expect(sent(1).map(event => ({ name: event.name, url: event.url, referrer: event.referrer, occurred_at: event.occurred_at }))).toEqual([
    { name: 'pageview', url: 'https://example.com/first', referrer: 'https://first.example/', occurred_at: '2026-01-01T00:00:01.000Z' },
    { name: 'pageview', url: 'https://example.com/second', referrer: 'https://second.example/', occurred_at: '2026-01-01T00:00:02.000Z' },
  ]);
});

it('installs lifecycle listeners before a tracker created in accepted returns', async () => {
  let fresh: Tracker | undefined; const collected: (string | undefined)[] = [];
  const first = tracker({ onResult: notice => {
    if (notice.status !== 'accepted') return;
    first.destroy(); fresh = tracker();
    collected.push(fresh.track('before_hide'));
    events.dispatchEvent(new Event('pagehide'));
    collected.push(fresh.track('after_hide'));
    events.dispatchEvent(new Event('pageshow'));
    collected.push(fresh.track('after_show'));
    events.dispatchEvent(new Event('pagehide'));
    collected.push(fresh.track('after_second_hide'));
  } });
  first.track('purchase'); await first.flush();
  expect(collected).toEqual([expect.any(String), undefined, expect.any(String), undefined]);
  expect(navigator.sendBeacon).toHaveBeenCalledTimes(2);
  const payloads = await Promise.all(vi.mocked(navigator.sendBeacon).mock.calls.map(async ([, body]) => JSON.parse(await (body as Blob).text()) as { events: ClientEvent[] }));
  expect(payloads.map(body => body.events.map(event => event.name))).toEqual([['before_hide'], ['after_show']]);
  await fresh?.flush(); expect(fetch).toHaveBeenCalledTimes(1);
});

it.each(['pushState', 'replaceState', 'popstate'])('observes immediate %s after the first auto tracker is created in accepted', async method => {
  let fresh: Tracker | undefined;
  const first = tracker({ onResult: notice => {
    if (notice.status !== 'accepted') return;
    first.destroy(); fresh = tracker({ mode: 'auto' }); navigate(method, '/next');
  } });
  first.track('purchase'); await first.flush(); await fresh?.flush();
  expect(sent(1).map(event => event.url)).toEqual(['https://example.com/catalog', 'https://example.com/next']);
});

it('flushes visibilitychange immediately after callback creation without consuming pagehide beacon', async () => {
  let fresh: Tracker | undefined;
  const first = tracker({ onResult: notice => {
    if (notice.status !== 'accepted') return;
    first.destroy(); fresh = tracker(); fresh.track('on_visibility');
    Object.assign(document, { visibilityState: 'hidden' }); events.dispatchEvent(new Event('visibilitychange'));
  } });
  first.track('purchase'); await first.flush(); await setImmediate();
  expect(fetch).toHaveBeenCalledTimes(2); expect(sent(1).map(event => event.name)).toEqual(['on_visibility']);
  expect(navigator.sendBeacon).not.toHaveBeenCalled();
  expect(fresh?.track('before_pagehide')).toBeTypeOf('string'); events.dispatchEvent(new Event('pagehide'));
  expect(navigator.sendBeacon).toHaveBeenCalledTimes(1);
});

it('installs subscriptions before diagnostic replaceState can reenter lifecycle', async () => {
  vi.stubGlobal('location', new URL('https://example.com/catalog#mlk_diag=mlk_prod_dt_00000000000000000000000000000test'));
  const originalReplace = history.replaceState; let reentered = false;
  history.replaceState = function (...args) { originalReplace.apply(history, args); reentered = true; events.dispatchEvent(new Event('pagehide')); };
  const instance = tracker({ mode: 'auto' });
  expect(reentered).toBe(true); expect(instance.track('after_hide')).toBeUndefined();
  await instance.flush(); expect(fetch).not.toHaveBeenCalled(); expect(navigator.sendBeacon).not.toHaveBeenCalled();
  events.dispatchEvent(new Event('pageshow')); expect(instance.track('restored')).toBeTypeOf('string');
});

it('restores both browser originals after destroy and callback recreation', async () => {
  const originalPush = history.pushState; const originalReplace = history.replaceState; let fresh: Tracker | undefined;
  const first = tracker({ mode: 'auto', onResult: notice => {
    if (notice.status !== 'accepted') return;
    first.destroy(); fresh = tracker({ mode: 'auto' });
  } });
  await first.flush(); fresh?.destroy();
  expect(history.pushState).toBe(originalPush); expect(history.replaceState).toBe(originalReplace);
});

it('preserves third-party wrappers above the SDK during immediate callback recreation navigation', async () => {
  let fresh: Tracker | undefined;
  const first = tracker({ mode: 'auto', onResult: notice => {
    if (notice.status !== 'accepted') return;
    first.destroy(); fresh = tracker({ mode: 'auto' }); history.pushState({}, '', '/next');
  } });
  const sdkPush = history.pushState; const sdkReplace = history.replaceState;
  const externalPush: History['pushState'] = function (...args) { sdkPush.apply(history, args); };
  const externalReplace: History['replaceState'] = function (...args) { sdkReplace.apply(history, args); };
  history.pushState = externalPush; history.replaceState = externalReplace;
  await first.flush(); await fresh?.flush();
  expect(sent(1).map(event => event.url)).toEqual(['https://example.com/catalog', 'https://example.com/next']);
  fresh?.destroy(); expect(history.pushState).toBe(externalPush); expect(history.replaceState).toBe(externalReplace);
});

it('keeps native history calls bounded after 10000 callback destroy and recreate cycles', async () => {
  const originalPush = history.pushState; const originalReplace = history.replaceState;
  let recreations = 0; let current: Tracker;
  const options = { mode: 'auto' as const, onResult: (notice: Notice): void => {
    if (notice.status !== 'accepted' || recreations >= 10000) return;
    recreations += 1; current.destroy(); current = tracker(options);
  } };
  current = tracker(options);
  for (let cycle = 0; cycle < 10000; cycle += 1) await current.flush();
  expect(recreations).toBe(10000);
  expect(() => { history.pushState({}, '', '/bounded'); history.replaceState({}, '', '/bounded-replaced'); }).not.toThrow();
  await current.flush(); expect(sent(10000).map(event => event.url)).toEqual(['https://example.com/catalog', 'https://example.com/bounded', 'https://example.com/bounded-replaced']);
  current.destroy(); expect(history.pushState).toBe(originalPush); expect(history.replaceState).toBe(originalReplace);
}, 30000);

it('completes pending lifecycle subscriptions before a nested tracker returns from an add wrapper', async () => {
  const add = globalThis.addEventListener;
  let nested: Tracker | undefined; let reentered = false;
  let before: string | undefined; let after: string | undefined;
  vi.spyOn(globalThis, 'addEventListener').mockImplementation((type, listener, options) => {
    add(type, listener, options);
    if (type !== 'pagehide' || reentered) return;
    reentered = true; nested = tracker(); before = nested.track('before_hide');
    events.dispatchEvent(new Event('pagehide')); events.dispatchEvent(new Event('pageshow'));
    after = nested.track('after_show');
  });
  const outer = tracker();
  expect(reentered).toBe(true); expect(before).toBeTypeOf('string'); expect(after).toBeTypeOf('string');
  expect(navigator.sendBeacon).toHaveBeenCalledTimes(1);
  await nested?.flush(); expect(sent(0).map(event => event.name)).toEqual(['after_show']);
  outer.destroy(); nested?.destroy();
});

it('completes pending popstate subscription before a nested auto tracker returns from an add wrapper', async () => {
  const add = globalThis.addEventListener;
  let nested: Tracker | undefined; let reentered = false;
  vi.spyOn(globalThis, 'addEventListener').mockImplementation((type, listener, options) => {
    if (type === 'popstate' && !reentered) {
      reentered = true; nested = tracker({ mode: 'auto' });
      navigate('popstate', '/immediate');
    }
    add(type, listener, options);
  });
  const outer = tracker({ mode: 'auto' }); await nested?.flush();
  expect(reentered).toBe(true);
  expect(sent(0).map(event => event.url)).toEqual(['https://example.com/catalog', 'https://example.com/immediate']);
  outer.destroy(); nested?.destroy();
});

it.each(['pushState', 'replaceState'] as const)('restores browser original when a retained SDK %s slot replaces the current epoch', method => {
  const original = history[method];
  const first = tracker({ mode: 'auto' }); const retained = history[method]; first.destroy();
  const second = tracker({ mode: 'auto' }); history[method] = retained;
  second.destroy(); expect(history[method]).toBe(original);
});

it('keeps fresh history ownership when restoration through a property wrapper creates a tracker', async () => {
  const originalPush = history.pushState; const originalReplace = history.replaceState;
  const first = tracker({ mode: 'auto' });
  let push = history.pushState; let fresh: Tracker | undefined; let reentered = false;
  Object.defineProperty(history, 'pushState', { configurable: true, get: () => push, set: (value: History['pushState']) => {
    push = value;
    if (value === originalPush && !reentered) { reentered = true; fresh = tracker({ mode: 'auto' }); }
  } });
  first.destroy(); history.replaceState({}, '', '/fresh'); await fresh?.flush();
  expect(reentered).toBe(true); expect(sent(0).map(event => event.url)).toEqual(['https://example.com/catalog', 'https://example.com/fresh']);
  fresh?.destroy(); expect(history.pushState).toBe(originalPush); expect(history.replaceState).toBe(originalReplace);
});

it.each(['pushState', 'replaceState', 'popstate'].flatMap(method => ['flush', 'pagehide'].flatMap(route => [false, true].map(rollback => ({ method, route, rollback })))))('expires transition-time snapshot budget for $method $route rollback=$rollback', async ({ method, route, rollback }) => {
  vi.useFakeTimers({ toFake: ['Date'] });
  const initialWall = Date.parse('2026-01-01T10:00:00.000Z');
  vi.setSystemTime(initialWall);
  let monotonic = 1000;
  vi.spyOn(performance, 'now').mockImplementation(() => monotonic);
  const notices: Notice[] = []; let moved = false;
  const instance = tracker({ mode: 'auto', onResult: notice => {
    notices.push(notice);
    if (notice.status !== 'accepted' || moved) return;
    moved = true;
    navigate(method, '/snapshot');
    vi.setSystemTime(initialWall + (rollback ? -60_000 : 16 * 60_000));
    monotonic += 16 * 60_000;
  } });
  await instance.flush();
  if (route === 'pagehide') events.dispatchEvent(new Event('pagehide'));
  else await instance.flush();
  expect(fetch).toHaveBeenCalledTimes(1); expect(navigator.sendBeacon).not.toHaveBeenCalled();
  const expired = notices.filter(notice => notice.code === 'retry_exhausted');
  expect(expired).toHaveLength(1);
  expect(notices.filter(notice => notice.event_id === expired[0]?.event_id)).toEqual(expired);
  await instance.flush(); events.dispatchEvent(new Event('pagehide'));
  expect(notices.filter(notice => notice.code === 'retry_exhausted')).toHaveLength(1);
});
