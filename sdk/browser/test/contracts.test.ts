import { describe, expect, it } from 'vitest';
import { readFileSync } from 'node:fs';
import { createHash } from 'node:crypto';
import { gzipSync } from 'node:zlib';
import { LIMITS, NON_RETRY_STATUSES } from '../src/limits';
import { cleanProperties, cleanReferrer, cleanUrl, cleanUrlStructure, isPii } from '../src/privacy';
const root = new URL('../../../docs/', import.meta.url);
const read = (path: string): string => readFileSync(new URL(path, root), 'utf8');
describe('normative sources', () => {
  it('pins request/queue limits and non-retry statuses to ADR text', () => {
    const one = read('adr/0001-durable-ingestion-log.md'); const two = read('adr/0002-event-time-and-dedup.md');
    expect(one).toContain('≤ 60 000 Б'); expect(one).toContain('≤ 100'); expect(one).toContain('≤ 524 288 Б'); expect(one).toContain('≤ 16 384 Б');
    expect(LIMITS).toMatchObject({ beaconBytes: 60000, batchEvents: 100, bodyBytes: 524288, eventBytes: 16384, attempts: 6, budgetMs: 900000, baseBackoffMs: 1000, maxBackoffMs: 60000 });
    expect(LIMITS).toMatchObject({ numericIdentifierWarningThreshold: 100_000_000, eventNameLength: 120, eventIdMinLength: 16, eventIdMaxLength: 64 });
    expect(two).toContain('Не больше 6'); expect(two).toContain('15 мин от создания события'); expect(two).toContain('от 1 с, full jitter, потолок 60 с');
    expect(two).toContain(NON_RETRY_STATUSES.join(', ')); expect(two).toContain('максимум из wall clock и monotonic');
    expect(read('contracts/api.openapi.yaml')).toContain('required: [index, status]'); expect(read('contracts/api.openapi.yaml')).toContain('enum: [accepted, duplicate, conflict, rejected]');
  });
  it('measures actual minified gzip artifact and verifies both paths plus SRI manifest', () => {
    const script = readFileSync(new URL('../dist/js/script.js', import.meta.url));
    const versioned = readFileSync(new URL('../dist/js/v0.1.0/script.js', import.meta.url));
    const manifest = JSON.parse(readFileSync(new URL('../dist/manifest.json', import.meta.url), 'utf8'));
    expect(versioned).toEqual(script); expect(script.length).toBe(manifest.minifiedBytes);
    expect(gzipSync(script).length).toBe(manifest.gzipBytes); expect(manifest.gzipBytes).toBeLessThanOrEqual(LIMITS.maxGzipBytes);
    expect(manifest.integrity).toBe(`sha384-${createHash('sha384').update(script).digest('base64')}`);
  });
});
describe('client privacy', () => {
  it('strips userinfo/fragment/unknown query, identifiers and referrer details', () => {
    expect(cleanUrl('https://user:pass@Example.com:443/orders/123456/?gclid=secret&utm_source=ad#mlk_diag=secret')).toBe('https://example.com/orders/:id?utm_source=ad');
    expect(cleanUrl('https://example.com/u/jane%40example.com')).toBe('https://example.com/u/:redacted');
  });
  it('redacts PII values and keys while keeping business context', () => {
    expect(cleanProperties({ customer_email: 'secret@example.com', plan: 'pro', contact: 'jane@example.com', order_id: 'safe' })).toEqual({ plan: 'pro', contact: '[redacted]', order_id: 'safe' });
    expect(isPii('4111 1111 1111 1111')).toBe(true); expect(isPii('DE89370400440532013000')).toBe(true);
  });
  it('normalizes safe URL golden fixtures best effort and is idempotent', () => {
    const fixtures = JSON.parse(read('contracts/fixtures/privacy/url.json'));
    for (const fixture of fixtures.cases) {
      if (fixture.expected.error_code || !fixture.input.url.startsWith('http')) continue;
      const cleaned = cleanUrl(fixture.input.url); expect(cleanUrl(cleaned)).toBe(cleaned);
      if (fixture.expected.canonical) expect(cleaned).toBe(fixture.expected.canonical.replace(/^http:/, 'https:'));
    }
  });
});

describe('shared privacy fixtures', () => {
  for (const name of ['pii_keys', 'pii_values']) {
    const fixtures = JSON.parse(read(`contracts/fixtures/privacy/${name}.json`));
    it.each(fixtures.cases)(`${name} $id`, fixture => {
      expect(cleanProperties(fixture.input.properties)).toEqual(fixture.expected.properties);
    });
  }
  for (const name of ['url', 'url_segments', 'url_query']) {
    const fixtures = JSON.parse(read(`contracts/fixtures/privacy/${name}.json`));
    it.each(fixtures.cases)(`${name} $id`, fixture => {
      if (fixture.expected.error_code) { expect(() => cleanUrl(fixture.input.url)).toThrow(); return; }
      const actual = cleanUrl(fixture.input.url);
      expect(cleanUrlStructure(fixture.input.url)).toEqual(fixture.expected.stored);
      expect(actual).toBe(fixture.expected.canonical.replace(/^http:/, 'https:'));
      expect(cleanUrl(actual)).toBe(actual);
    });
  }
  const referrers = JSON.parse(read('contracts/fixtures/privacy/referrer.json')).cases;
  it.each(referrers)('referrer $id', fixture => {
    const actual = cleanReferrer(fixture.input.referrer);
    expect(actual ? new URL(actual).hostname.replace(/^\[|\]$/g, '') : null).toBe(fixture.expected.stage1?.replace(/^\[|\]$/g, '') ?? null);
  });
});
