import { execFileSync } from 'node:child_process';
import { fileURLToPath } from 'node:url';
import { afterEach, expect, it, vi } from 'vitest';
import { createTracker } from '../src/index';
import { cleanUrl } from '../src/privacy';
import { publicId } from './ids';

const inputs = [
  '/u/jane%40example.com%', '/u/%GGjane%40example.com', '/u/%FFjane%40example.com',
  '/u/jane%40example.com%C3%28', '/u/jane%40example.com%E2%82', '/u/%EF%BB%BFjane%40example.com%',
  '/u/%40jane%', '/u/price%GG', '/u/%FFcatalog', '/u/price%2Bplus%', '/u/jane%2540example.com%',
];
const reference = JSON.parse(execFileSync('python3', ['-B', '-c', `
import json, sys
sys.path.insert(0, sys.argv[1])
from checks.privacy_rules import clean_url
print(json.dumps([clean_url(value) for value in json.load(sys.stdin)]))
`, fileURLToPath(new URL('../../../docs/contracts/fixtures', import.meta.url))], { input: JSON.stringify(inputs), encoding: 'utf8' })) as { path: string }[];

afterEach(() => { vi.unstubAllGlobals(); });
it.each(inputs.map((input, index) => ({ input, expected: reference[index]?.path })))('matches normative percent-decoding and public delivery for $input', async ({ input, expected }) => {
  expect(expected).toBeTypeOf('string');
  expect(cleanUrl(input)).toBe(expected);
  expect(cleanUrl(cleanUrl(input))).toBe(expected);
  vi.stubGlobal('location', new URL(`https://example.com${input}`));
  vi.stubGlobal('document', { referrer: '' });
  vi.stubGlobal('addEventListener', vi.fn()); vi.stubGlobal('removeEventListener', vi.fn());
  const bodies: { events: { event_id: string; url: string }[] }[] = [];
  vi.stubGlobal('fetch', vi.fn(async (_url, init) => {
    const body = JSON.parse(String(init?.body));
    bodies.push(body);
    return Response.json({ results: body.events.map((event: { event_id: string }, index: number) => ({ index, event_id: event.event_id, status: 'accepted' })) }, { status: 202 });
  }));
  const tracker = createTracker({ project: publicId('percent'), endpoint: 'https://ingest.example/v1/events', mode: 'manual' });
  try {
    expect(tracker.track('download')).toBeTypeOf('string'); await tracker.flush(); expect(fetch).toHaveBeenCalledTimes(1);
    expect(bodies[0]?.events[0]?.url).toBe(`https://example.com${expected}`);
  }
  finally { tracker.destroy(); }
});
