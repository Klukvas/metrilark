import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import type { Tracker } from '../src/index';
import { publicId } from './ids';
let exposed: Tracker | undefined;
let browser: Record<string, unknown>;
beforeEach(() => {
  vi.resetModules();
  const events = new EventTarget();
  class Script { dataset = { project: publicId('script'), mode: 'auto', endpoint: 'https://ingest.example/v1/events' }; src = 'https://ingest.example/js/script.js'; }
  browser = {};
  vi.stubGlobal('HTMLScriptElement', Script);
  vi.stubGlobal('document', { currentScript: new Script(), referrer: '' });
  vi.stubGlobal('location', new URL('https://example.com/'));
  vi.stubGlobal('window', browser);
  vi.stubGlobal('history', { pushState: () => {}, replaceState: () => {} });
  vi.stubGlobal('addEventListener', events.addEventListener.bind(events));
  vi.stubGlobal('removeEventListener', events.removeEventListener.bind(events));
  vi.stubGlobal('fetch', vi.fn(async (_url, init) => Response.json({ results: (JSON.parse(String(init?.body)) as { events: { event_id: string }[] }).events.map((event, index) => ({ index, event_id: event.event_id, status: 'accepted' })) }, { status: 202 })));
});
afterEach(() => { exposed?.destroy(); exposed = undefined; vi.restoreAllMocks(); vi.unstubAllGlobals(); });
it('publishes a fully registered public tracker before defineProperty wrapper reentry', async () => {
  const define = Object.defineProperty; const flushes: Promise<void>[] = [];
  vi.spyOn(Object, 'defineProperty').mockImplementation((target, key, descriptor) => {
    if (target === browser && key === 'metrilark') {
      exposed = descriptor.value as Tracker; exposed.track('from_wrapper'); flushes.push(exposed.flush()); exposed.destroy();
    }
    return define(target, key, descriptor);
  });
  await import('../src/script'); await Promise.all(flushes);
  expect(fetch).toHaveBeenCalledTimes(1);
  expect((JSON.parse(String(vi.mocked(fetch).mock.calls[0]?.[1]?.body)) as { events: unknown[] }).events).toHaveLength(2);
  expect(exposed?.track('after_destroy')).toBeUndefined();
});
it('cleans up the public tracker if defineProperty wrapper fails', async () => {
  const define = Object.defineProperty;
  vi.spyOn(Object, 'defineProperty').mockImplementation((target, key, descriptor) => {
    if (target === browser && key === 'metrilark') { exposed = descriptor.value as Tracker; throw new Error('publication_failed'); }
    return define(target, key, descriptor);
  });
  await expect(import('../src/script')).resolves.toBeDefined();
  expect(exposed?.track('after_failure')).toBeUndefined(); await exposed?.flush(); expect(fetch).not.toHaveBeenCalled();
});
it('a second copy of the script leaves the first tracker alone and adds no pageview', async () => {
  await import('../src/script');
  const first = (browser as { metrilark?: Tracker }).metrilark; exposed = first;
  vi.resetModules();
  await import('../src/script');
  expect((browser as { metrilark?: Tracker }).metrilark).toBe(first);
  await first?.flush();
  const names = vi.mocked(fetch).mock.calls.flatMap(call => (JSON.parse(String(call[1]?.body)) as { events: { name: string }[] }).events.map(event => event.name));
  expect(names).toEqual(['pageview']);
});
it.each([
  ['an inline script without src or endpoint', { src: '', dataset: { project: publicId('script'), mode: 'auto' } }],
  ['a malformed project', { dataset: { project: 'mlk_prod_pk_typo', mode: 'auto' } }],
  ['a malformed endpoint', { dataset: { project: publicId('script'), endpoint: 'https://ingest.example/other' } }],
])('stays silent on the page with %s', async (_name, override) => {
  const script = Object.assign((document as { currentScript: object }).currentScript, override);
  vi.stubGlobal('document', { currentScript: script, referrer: '' });
  await expect(import('../src/script')).resolves.toBeDefined();
  expect((browser as { metrilark?: Tracker }).metrilark).toBeUndefined();
  expect(fetch).not.toHaveBeenCalled();
});
