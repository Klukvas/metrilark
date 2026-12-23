import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import type { createTracker as createTrackerType, Tracker } from '../src/index';
import type { Notice } from '../src/types';
import { publicId } from './ids';
let createTracker: typeof createTrackerType;
let events: EventTarget;
const trackers: Tracker[] = [];
beforeEach(async () => {
  vi.resetModules();
  ({ createTracker } = await import('../src/index'));
  events = new EventTarget();
  vi.stubGlobal('location', new URL('https://example.com/catalog'));
  vi.stubGlobal('document', { referrer: '' });
  const move = (_data: unknown, _unused: string, url?: string | URL | null): void => { if (url) vi.stubGlobal('location', new URL(url, location.href)); };
  vi.stubGlobal('history', { pushState: move, replaceState: move });
  vi.stubGlobal('addEventListener', events.addEventListener.bind(events));
  vi.stubGlobal('removeEventListener', events.removeEventListener.bind(events));
  vi.stubGlobal('navigator', { sendBeacon: vi.fn((_url: string, _body: Blob) => true) });
  vi.stubGlobal('fetch', vi.fn(async (_url, init) => Response.json({ results: (JSON.parse(String(init?.body)) as { events: { event_id: string }[] }).events.map((event, index) => ({ index, event_id: event.event_id, status: 'accepted' })) }, { status: 202 })));
});
afterEach(() => { trackers.forEach(instance => instance.destroy()); trackers.length = 0; vi.restoreAllMocks(); vi.unstubAllGlobals(); });
const tracker = (options: Partial<Parameters<typeof createTracker>[0]> = {}): Tracker => {
  const instance = createTracker({ project: publicId('reentry'), endpoint: 'https://ingest.example/v1/events', mode: 'manual', ...options });
  trackers.push(instance); return instance;
};

it.each(['pagehide', 'pageshow'])('preserves fresh lifecycle listeners when the %s remover recreates a public tracker', async typeToReenter => {
  const first = tracker(); const remove = globalThis.removeEventListener;
  let fresh: Tracker | undefined; let reentered = false;
  vi.spyOn(globalThis, 'removeEventListener').mockImplementation((type, listener, options) => {
    if (type === typeToReenter && !reentered) { reentered = true; fresh = tracker(); }
    remove(type, listener, options);
  });
  first.destroy(); expect(reentered).toBe(true);
  expect(fresh?.track('before_hide')).toBeTypeOf('string');
  events.dispatchEvent(new Event('pagehide'));
  expect(fresh?.track('while_hidden')).toBeUndefined();
  await fresh?.flush(); expect(fetch).not.toHaveBeenCalled(); expect(navigator.sendBeacon).toHaveBeenCalledTimes(1);
  events.dispatchEvent(new Event('pageshow'));
  expect(fresh?.track('restored')).toBeTypeOf('string'); await fresh?.flush(); expect(fetch).toHaveBeenCalledTimes(1);
});

it.each(['stringify', 'parse'])('refuses enqueue invalidated by a JSON.%s wrapper destroying the public tracker', async boundary => {
  const notices: Notice[] = []; const instance = tracker({ onResult: notice => notices.push(notice) }); let reentered = false;
  if (boundary === 'stringify') {
    const stringify = JSON.stringify;
    vi.spyOn(JSON, 'stringify').mockImplementation((value, ...args) => {
      if (typeof value === 'object' && value !== null && 'schema_version' in value && !reentered) { reentered = true; instance.destroy(); }
      return stringify(value, ...args);
    });
  } else {
    const parse = JSON.parse;
    vi.spyOn(JSON, 'parse').mockImplementation((value, ...args) => {
      if (value.includes('"schema_version":1') && !reentered) { reentered = true; instance.destroy(); }
      return parse(value, ...args);
    });
  }
  expect(instance.track('purchase')).toBeUndefined(); expect(reentered).toBe(true);
  await instance.flush(); events.dispatchEvent(new Event('pagehide'));
  expect(fetch).not.toHaveBeenCalled(); expect(navigator.sendBeacon).not.toHaveBeenCalled(); expect(notices).toEqual([]);
});

it.each([{ status: 410, code: 'project_unavailable' }, { status: 429, code: 'quota_exceeded' }])('preserves initiator-first $code notices when the second-created tracker terminates', async failure => {
  const notices: Notice[] = []; const one = tracker({ onResult: notice => notices.push(notice) }); const two = tracker({ onResult: notice => notices.push(notice) });
  const first = one.track('first'); const initiating = two.track('initiating');
  vi.mocked(fetch).mockImplementationOnce(async () => Response.json({ code: failure.code }, { status: failure.status }));
  await two.flush(); await one.flush();
  expect(notices.map(notice => notice.event_id)).toEqual([initiating, first]);
  expect(notices.every(notice => notice.status === 'stopped' && notice.code === failure.code)).toBe(true); expect(fetch).toHaveBeenCalledTimes(1);
});
