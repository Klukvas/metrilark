// Decisions of the 2-04 council (D1 diagnostic token format, D2 PublicId
// format, D3 5xx outside ADR-0002 §11), through the public tracker.
import { readFileSync } from 'node:fs';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { createTracker, type Notice, type Tracker } from '../src/index';
import { DIAGNOSTIC_TOKEN_PATTERN, PUBLIC_ID_PATTERN } from '../src/limits';
import { TEST_DIAGNOSTIC_TOKEN, publicId } from './ids';

const trackers: Tracker[] = [];
let count = 0;
beforeEach(() => {
  count += 1;
  vi.stubGlobal('location', new URL('https://example.com/page'));
  vi.stubGlobal('document', { referrer: '' });
  const move = (_data: unknown, _unused: string, url?: string | URL | null): void => { if (url) vi.stubGlobal('location', new URL(url, location.href)); };
  vi.stubGlobal('history', { state: null, pushState: move, replaceState: move });
  const events = new EventTarget();
  vi.stubGlobal('addEventListener', events.addEventListener.bind(events));
  vi.stubGlobal('removeEventListener', events.removeEventListener.bind(events));
  vi.stubGlobal('fetch', vi.fn(async (_url: unknown, init?: RequestInit) => {
    const body = JSON.parse(String(init?.body));
    const sent: { event_id: string }[] = body.events ?? [body];
    return Response.json({ results: sent.map((event, index) => ({ index, event_id: event.event_id, status: 'accepted' })) }, { status: 202 });
  }));
});
afterEach(() => { trackers.forEach(tracker => tracker.destroy()); trackers.length = 0; vi.restoreAllMocks(); vi.unstubAllGlobals(); });
const tracker = (overrides: Partial<Parameters<typeof createTracker>[0]> = {}): Tracker => {
  const instance = createTracker({ project: publicId(count), endpoint: 'https://ingest.example/v1/events', mode: 'manual', ...overrides });
  trackers.push(instance); return instance;
};
const sentUrls = (): URL[] => vi.mocked(fetch).mock.calls.map(call => new URL(String(call[0])));
const sentNames = (): string[] => vi.mocked(fetch).mock.calls.flatMap(call => {
  const body = JSON.parse(String(call[1]?.body));
  return (body.events ?? [body]).map((event: { name: string }) => event.name);
});

// One source of truth: the SDK patterns are the contract's, character for character.
it.each([
  ['PublicId', PUBLIC_ID_PATTERN],
  ['DiagnosticTokenInput', DIAGNOSTIC_TOKEN_PATTERN],
])('uses the %s pattern of the OpenAPI contract', (schema, pattern) => {
  const openapi = readFileSync(new URL('../../../docs/contracts/api.openapi.yaml', import.meta.url), 'utf8');
  const section = openapi.match(new RegExp(`^    ${schema}:\\n([\\s\\S]*?)(?=^    [A-Za-z])`, 'm'))?.[1];
  expect(section?.match(/^      pattern: '([^']+)'$/m)?.[1]).toBe(pattern.source);
});

const invalidTokens = [
  ['short', 'mlk_prod_dt_abc'],
  ['5000 bytes', `mlk_prod_dt_${'a'.repeat(5000)}`],
  ['a public id', 'mlk_prod_pk_00000000000000000000000000000test'],
  ['an excluded letter', `mlk_prod_dt_${'0'.repeat(32)}u`],
  ['empty', ''],
] as const;

it.each(invalidTokens)('D1: drops a %s #mlk_diag token locally and still sends the ordinary pageview', async (_name, token) => {
  vi.stubGlobal('location', new URL(`https://example.com/page#tab=1&mlk_diag=${token}`));
  const notices: Notice[] = [];
  const instance = tracker({ mode: 'auto', onResult: notice => notices.push(notice) });
  await instance.flush();
  expect(location.hash).toBe('#tab=1');
  expect(sentUrls()).toHaveLength(1);
  expect(sentUrls()[0]?.searchParams.has('dt')).toBe(false);
  expect(sentNames()).toEqual(['pageview']);
  expect(notices).toContainEqual({ status: 'dropped', code: 'diagnostic_token_invalid' });
});

it.each(invalidTokens)('D1: in manual mode a %s token sends nothing and ordinary tracking goes on', async (_name, token) => {
  vi.stubGlobal('location', new URL(`https://example.com/page#mlk_diag=${token}`));
  const notices: Notice[] = [];
  const instance = tracker({ onResult: notice => notices.push(notice) });
  await instance.flush();
  expect(fetch).not.toHaveBeenCalled();
  expect(notices).toEqual([{ status: 'dropped', code: 'diagnostic_token_invalid' }]);
  instance.track('signup'); await instance.flush();
  expect(sentNames()).toEqual(['signup']);
  expect(sentUrls()[0]?.searchParams.has('dt')).toBe(false);
});

it('D1: sends a mixed-case well-formed token unchanged; the server normalises it', async () => {
  const token = 'MlK_PrOd_Dt_00000000000000000000000000000TEST';
  vi.stubGlobal('location', new URL(`https://example.com/page#mlk_diag=${token}`));
  const instance = tracker(); await instance.flush();
  expect(sentUrls()[0]?.searchParams.get('dt')).toBe(token);
  expect(TEST_DIAGNOSTIC_TOKEN).toMatch(DIAGNOSTIC_TOKEN_PATTERN);
});

it.each([
  ['32 characters', `mlk_prod_pk_${'0'.repeat(32)}`],
  ['34 characters', `mlk_prod_pk_${'0'.repeat(34)}`],
  ['the letter i', `mlk_prod_pk_${'0'.repeat(32)}i`],
  ['the letter l', `mlk_prod_pk_${'0'.repeat(32)}l`],
  ['the letter o', `mlk_prod_pk_${'0'.repeat(32)}o`],
  ['the letter u', `mlk_prod_pk_${'0'.repeat(32)}u`],
  ['a diagnostic token', TEST_DIAGNOSTIC_TOKEN],
  ['a short legacy id', 'mlk_prod_pk_test'],
])('D2: refuses a PublicId with %s at createTracker', (_name, project) => {
  expect(() => tracker({ project })).toThrow('invalid_project');
  expect(fetch).not.toHaveBeenCalled();
});

it('D2: accepts a well-formed staging PublicId in upper case', async () => {
  const project = `MLK_STG_PK_${'0'.repeat(29)}TEST`;
  const instance = tracker({ project }); instance.track('signup'); await instance.flush();
  expect(sentUrls()[0]?.searchParams.get('pid')).toBe(project.toLowerCase());
});

it.each([500, 501, 505, 599])('D3: drops HTTP %s once as server_error, without a retry', async status => {
  vi.useFakeTimers();
  try {
    vi.stubGlobal('fetch', vi.fn(async () => new Response('', { status })));
    const notices: Notice[] = [];
    const instance = tracker({ onResult: notice => notices.push(notice) });
    const id = instance.track('signup'); await instance.flush();
    await vi.advanceTimersByTimeAsync(15 * 60_000);
    expect(fetch).toHaveBeenCalledTimes(1);
    expect(notices).toEqual([{ event_id: id, status: 'dropped', code: 'server_error' }]);
  } finally { vi.useRealTimers(); }
});
