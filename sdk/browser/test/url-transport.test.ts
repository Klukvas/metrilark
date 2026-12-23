import { readFileSync } from 'node:fs';
import { afterEach, expect, it, vi } from 'vitest';
import { createTracker, type Tracker } from '../src/index';
import { cleanUrlStructure, transportUrl, type CleanedUrl } from '../src/privacy';
import type { ClientEvent, Notice } from '../src/types';
import { LINEAR_BOUND_MS } from './linear-bound';
import { publicId } from './ids';

type Fixture = { id: string; input: { sdk_url?: string; prepared_url?: CleanedUrl }; expected: { transport: string | null; prepared: CleanedUrl; transport_bytes: number | null } };
const fixtures: Fixture[] = JSON.parse(readFileSync(new URL('../../../docs/contracts/fixtures/privacy/url_transport.json', import.meta.url), 'utf8')).cases;
const trackers: Tracker[] = [];
afterEach(() => { trackers.forEach(tracker => tracker.destroy()); trackers.length = 0; vi.restoreAllMocks(); vi.unstubAllGlobals(); vi.useRealTimers(); });
function setup(input: string, onResult?: (notice: Notice) => void): Tracker {
  vi.stubGlobal('location', new URL(input, 'https://example.com'));
  vi.stubGlobal('document', { referrer: '' });
  vi.stubGlobal('addEventListener', vi.fn()); vi.stubGlobal('removeEventListener', vi.fn());
  vi.stubGlobal('fetch', vi.fn(async (_url, init) => Response.json({ results: (JSON.parse(String(init?.body)) as { events: ClientEvent[] }).events.map((event, index) => ({ index, event_id: event.event_id, status: 'accepted' })) }, { status: 202 })));
  const tracker = createTracker({ project: publicId('transport'), endpoint: 'https://ingest.example/v1/events', mode: 'manual', onResult });
  trackers.push(tracker); return tracker;
}
it.each(fixtures.filter(fixture => fixture.input.sdk_url && !fixture.input.sdk_url.startsWith('custom:')))('public transport $id preserves the event and sends only prepared URL', async fixture => {
  const tracker = setup(fixture.input.sdk_url ?? '');
  expect(tracker.pageview()).toBeTypeOf('string'); expect(tracker.track('purchase', { plan: 'pro' })).toBeTypeOf('string');
  await tracker.flush();
  expect(fetch).toHaveBeenCalledTimes(1);
  const events = (JSON.parse(String(vi.mocked(fetch).mock.calls[0]?.[1]?.body)) as { events: ClientEvent[] }).events;
  expect(events).toHaveLength(2);
  for (const event of events) {
    const expected = fixture.expected.transport?.startsWith('/') ? `https://example.com${fixture.expected.transport}` : fixture.expected.transport;
    expect(event.url ?? null).toBe(expected);
    if (event.url) expect(cleanUrlStructure(event.url)).toEqual({ ...fixture.expected.prepared, host: fixture.expected.prepared.host ?? 'example.com' });
  }
});

// Same immutable corpus loader as contracts.test.ts, including the direct prepared input.
it.each(fixtures)('transport corpus $id matches prepared structure and fixed point', fixture => {
  const structure = fixture.input.sdk_url ? cleanUrlStructure(fixture.input.sdk_url) : fixture.input.prepared_url;
  if (!structure) throw new Error('Missing transport fixture input');
  const before = JSON.stringify(structure);
  const actual = transportUrl(structure);
  expect(actual.url ?? null).toBe(fixture.expected.transport);
  expect(actual.prepared).toEqual(fixture.expected.prepared);
  expect(JSON.stringify(structure)).toBe(before);
  if (actual.url) {
    expect(new TextEncoder().encode(actual.url).length).toBe(fixture.expected.transport_bytes);
    expect(cleanUrlStructure(actual.url)).toEqual(actual.prepared);
    expect(transportUrl(cleanUrlStructure(actual.url)).url).toBe(actual.url);
  }
});

it('keeps diagnostics numeric, immutable and unchanged by retrying prepared request bytes', async () => {
  vi.useFakeTimers({ toFake: ['Date'] });
  let monotonic = 1000;
  vi.spyOn(performance, 'now').mockImplementation(() => monotonic);
  vi.spyOn(Math, 'random').mockReturnValue(0);
  const dropRef = fixtures.find(fixture => fixture.id === 'drop-ref');
  const longIdn = fixtures.find(fixture => fixture.id === 'long-idn');
  if (!dropRef?.input.sdk_url || !longIdn?.input.sdk_url) throw new Error('Missing reference fixture');
  const tracker = setup(dropRef.input.sdk_url);
  expect(tracker.diagnostics()).toEqual({ excludedUrlParameters: 0, omittedUrls: 0 });
  tracker.track('purchase');
  vi.mocked(fetch).mockImplementationOnce(async () => new Response('', { status: 503 }));
  await tracker.flush();
  expect(tracker.diagnostics()).toEqual({ excludedUrlParameters: 1, omittedUrls: 0 });
  const before = tracker.diagnostics();
  Object.assign(before, { excludedUrlParameters: 999 });
  vi.stubGlobal('location', new URL(longIdn.input.sdk_url));
  tracker.pageview();
  const after = tracker.diagnostics();
  expect(after).toEqual({ excludedUrlParameters: 1, omittedUrls: 1 });
  expect(JSON.stringify(after)).not.toContain('https');
  monotonic += 1;
  await tracker.flush();
  expect(vi.mocked(fetch).mock.calls[1]?.[1]?.body).toBe(vi.mocked(fetch).mock.calls[0]?.[1]?.body);
  expect(tracker.diagnostics()).toEqual(after);
  await tracker.flush();
  const last = JSON.parse(String(vi.mocked(fetch).mock.calls[2]?.[1]?.body)) as { events: ClientEvent[] };
  expect(last.events).toHaveLength(1); expect(last.events[0]).not.toHaveProperty('url');
});

it('omits an invalid reparsed host and preserves the remaining public event', async () => {
  const tracker = setup('https://example.1../private?email=secret');
  expect(tracker.track('purchase', { plan: 'pro' })).toBeTypeOf('string');
  await tracker.flush();
  const event = (JSON.parse(String(vi.mocked(fetch).mock.calls[0]?.[1]?.body)) as { events: ClientEvent[] }).events[0];
  expect(event).toMatchObject({ name: 'purchase', properties: { plan: 'pro' } });
  expect(event).not.toHaveProperty('url');
  expect(tracker.diagnostics()).toEqual({ excludedUrlParameters: 0, omittedUrls: 1 });
});

it('commits preparation counters and queued payload before timer-wrapper reentry', async () => {
  const dropRef = fixtures.find(fixture => fixture.id === 'drop-ref');
  if (!dropRef?.input.sdk_url) throw new Error('Missing reference fixture');
  const tracker = setup(dropRef.input.sdk_url);
  const nativeSet = globalThis.setTimeout;
  let observed: ReturnType<Tracker['diagnostics']> | undefined; let reentered = false;
  vi.spyOn(globalThis, 'setTimeout').mockImplementation(((callback: () => void, delay?: number) => {
    if (!reentered) { reentered = true; observed = tracker.diagnostics(); void tracker.flush(); }
    return nativeSet(callback, delay);
  }) as typeof setTimeout);
  tracker.pageview(); await tracker.flush();
  expect(observed).toEqual({ excludedUrlParameters: 1, omittedUrls: 0 });
  expect(fetch).toHaveBeenCalledTimes(1);
});

it.each([
  { label: 'internal C0/space run', input: `https://example.com/a${' '.repeat(65_536)}b`, omitted: 0 },
  { label: 'internal host dots', input: `https://a${'.'.repeat(65_536)}b/catalog`, omitted: 1 },
  { label: 'many path segments', input: `https://example.com/${'sale/'.repeat(16_384)}end`, omitted: 0 },
])('bounds stage 1 and public preparation for long $label input', async ({ input, omitted }) => {
  const tracker = setup(input);
  const started = performance.now();
  cleanUrlStructure(input);
  expect(tracker.pageview()).toBeTypeOf('string');
  const elapsed = performance.now() - started;
  expect(elapsed, `public URL preparation took ${elapsed.toFixed(2)}ms`).toBeLessThan(LINEAR_BOUND_MS);
  await tracker.flush();
  expect(fetch).toHaveBeenCalledTimes(1);
  expect(tracker.diagnostics()).toEqual({ excludedUrlParameters: 0, omittedUrls: omitted });
});

it('removes all six oversized transport parameters without restoring a later duplicate', async () => {
  const host = `${'a.'.repeat(900)}com`;
  const names = ['utm_source', 'utm_medium', 'utm_campaign', 'utm_term', 'utm_content', 'ref'];
  const tracker = setup(`https://${host}/a?${names.map(name => `${name}=${'%25'.repeat(128)}`).join('&')}&ref=restore`);
  expect(tracker.track('purchase')).toBeTypeOf('string'); await tracker.flush();
  const event = (JSON.parse(String(vi.mocked(fetch).mock.calls[0]?.[1]?.body)) as { events: ClientEvent[] }).events[0];
  expect(event?.url).toBe(`https://${host}/a`);
  expect(tracker.diagnostics()).toEqual({ excludedUrlParameters: 6, omittedUrls: 0 });
});
