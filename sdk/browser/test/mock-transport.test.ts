import { describe, expect, it } from 'vitest';
import { Readable } from 'node:stream';
import type { IncomingMessage, ServerResponse } from 'node:http';
import { readFileSync } from 'node:fs';
import { createMockServer } from './mock-server.mjs';
import { diagnosticError, extractTransportContract, parsePayload, transportError, validateResponse } from './mock-contract.mjs';

const publicId = 'mlk_prod_pk_00000000000000000000000000000test';
const plain = { 'content-type': 'text/plain' };
const project = { 'x-metrilark-project': publicId };
const bearer = { authorization: 'Bearer mlk_prod_sk_mock' };
const event = { schema_version: 1, event_id: 'mock_transport_0001', name: 'pageview', occurred_at: '2026-11-16T10:00:00Z' };
const json = JSON.stringify(event);
const openapi = readFileSync(new URL('../../../docs/contracts/api.openapi.yaml', import.meta.url), 'utf8');

describe('OpenAPI transport extraction and closed mock responses', () => {
  it('extracts the merged request media types', () => {
    expect(extractTransportContract(openapi)).toEqual({ mediaTypes: ['application/json', 'text/plain'] });
  });
  it.each([
    ['text/plain:', 'text/xml:'],
    ['in: query\n      name: pid', 'in: header\n      name: pid'],
    ['2. Нет учётных данных — 401 unauthorized', '2. Нет учётных данных — 415 unsupported_media_type'],
    ['повтор dt — 400 diagnostic_token_invalid.', 'повтор dt — 400 invalid_payload.'],
    ['Bare text/plain или единственный charset=utf-8;', 'Bare text/plain запрещён;'],
    ['- publicProjectIdQuery: []', '- anotherQuery: []'],
  ])('fails closed when source changes: %s', (before, after) => {
    expect(() => extractTransportContract(openapi.replace(before, after))).toThrow('extractor needs review');
  });
  it('retains closed response fields and enums', () => {
    expect(() => validateResponse(202, { results: [{ index: 0, status: 'future' }] })).toThrow();
    expect(() => validateResponse(202, { results: [{ index: 0, status: 'accepted', future: true }] })).toThrow();
    expect(() => validateResponse(400, { code: 'future', message: 'Invalid', request_id: 'mock' })).toThrow();
    expect(() => validateResponse(400, { code: 'invalid_payload', message: 'Invalid', request_id: 'mock', future: true })).toThrow();
  });
});

describe('transport matrix and precedence before lookup', () => {
  it.each(['text/plain', 'TEXT/PLAIN;CHARSET=UtF-8', 'text/plain; charset="UTF-8"', ' text/plain ; charset = utf-8\t'])('accepts public query with %s', contentType => {
    expect(transportError({ 'content-type': contentType }, new URLSearchParams({ pid: publicId }))).toBeUndefined();
  });
  it.each(['application/json', 'APPLICATION/JSON; Charset = "UTF-8"'])('retains public header and backend Bearer with %s', contentType => {
    for (const auth of [project, bearer]) expect(transportError({ 'content-type': contentType, ...auth }, new URLSearchParams())).toBeUndefined();
  });
  it.each([
    [plain, '', 401, 'unauthorized'],
    [{}, 'dt=one&dt=two', 401, 'unauthorized'],
    [{ 'content-type': 'application/xml' }, '', 401, 'unauthorized'],
    [{ ...plain, ...project }, '', 415, 'unsupported_media_type'],
    [{ ...plain, ...bearer }, '', 415, 'unsupported_media_type'],
    [{ ...plain, ...project }, `pid=${publicId}`, 400, 'invalid_payload'],
    [{ ...plain, ...bearer }, `pid=${publicId}`, 400, 'invalid_payload'],
    [{ 'content-type': 'application/json', ...project, ...bearer }, '', 400, 'invalid_payload'],
    [{}, `pid=${publicId}&pid=second`, 400, 'invalid_payload'],
    [{}, `pid=${publicId}&dt=one&dt=two`, 400, 'diagnostic_token_invalid'],
    [{ 'content-type': 'application/json' }, `pid=${publicId}`, 415, 'unsupported_media_type'],
    [{ ...plain, ...project, ...bearer }, `pid=${publicId}&pid=mlk_prod_sk_mock&dt=one&dt=two`, 403, 'wrong_key_type'],
    [{}, 'pid=mlk_stg_sk_mock', 403, 'wrong_key_type'],
    [{ ...plain, 'x-metrilark-project': 'mlk_prod_sk_mock' }, '', 403, 'wrong_key_type'],
    [{ ...plain, authorization: 'Bearer mlk_prod_pk_mock' }, '', 403, 'wrong_key_type'],
    [{}, `pid=${publicId}&pid=mlk%5Fprod%5Fsk%5Fmock`, 403, 'wrong_key_type'],
    [{}, 'pid=prefix_mlk_prod_sk_mock', 415, 'unsupported_media_type'],
  ] as const)('chooses status/code for competing violations %#', (headers, query, status, code) => {
    expect(transportError(headers, new URLSearchParams(query))).toEqual({ status, code });
  });
  it.each([undefined, '', 'multipart/form-data;boundary=x', 'application/x-www-form-urlencoded', 'application/xml', 'text/plain;charset=us-ascii', 'text/plain;format=flowed', 'text/plain;charset=utf-8;charset=UTF-8', 'text/plain;charset=utf-8;', 'text/plain;charset=utf-8\n'])('rejects unsupported Content-Type %s', contentType => {
    expect(transportError(contentType === undefined ? {} : { 'content-type': contentType }, new URLSearchParams({ pid: publicId }))).toEqual({ status: 415, code: 'unsupported_media_type' });
  });
  it('rejects Content-Encoding', () => {
    expect(transportError({ ...plain, 'content-encoding': 'identity' }, new URLSearchParams({ pid: publicId }))).toEqual({ status: 415, code: 'unsupported_media_type' });
  });
  it.each(['', 'not-a-version', 'browser/999.0.0', 'one&sdk=two'])('sdk never causes refusal: %s', sdk => {
    expect(transportError(plain, new URLSearchParams(`pid=${publicId}&sdk=${sdk}`))).toBeUndefined();
  });
  it('checks all raw credential values before normalized headers', () => {
    expect(transportError(project, new URLSearchParams(), ['X-Metrilark-Project', publicId, 'X-Metrilark-Project', 'mlk_prod_sk_mock'])).toEqual({ status: 403, code: 'wrong_key_type' });
  });
});

describe('UTF-8 payload', () => {
  it('accepts bare UTF-8 including non-ASCII JSON', () => {
    expect(parsePayload(Buffer.from('{"name":"Київ 🚀"}')).body).toEqual({ name: 'Київ 🚀' });
  });
  it.each([Buffer.from([0xc3, 0x28]), Buffer.concat([Buffer.from([0xef, 0xbb, 0xbf]), Buffer.from(json)]), Buffer.from('{'), Buffer.from('null')])('rejects invalid bytes/BOM/JSON without substitution %#', bytes => {
    expect(() => parsePayload(bytes)).toThrow();
  });
});

describe('mock request handler in process', () => {
  const server = createMockServer();
  const handler = server.listeners('request')[0];
  const dispatch = async (path: string, rawHeaders: string[], bytes: Buffer): Promise<{ status: number; body: { code?: string; details?: unknown }; headers: Record<string, string> }> => {
    if (!handler) throw new Error('Missing mock request handler');
    const headers = Object.fromEntries(rawHeaders.flatMap((name, index) => index % 2 === 0 ? [[name.toLowerCase(), rawHeaders[index + 1]]] : []));
    // Exercise the real handler and byte stream without binding a sandbox-restricted port.
    const incoming = Object.assign(Readable.from([bytes.subarray(0, 1), bytes.subarray(1)]), {
      url: path, method: 'POST', socket: { localPort: 3185 }, headers, rawHeaders,
    });
    let status = 200; let output = ''; const replyHeaders: Record<string, string> = {};
    const response = {
      setHeader: (name: string, value: string) => { replyHeaders[name] = value; },
      writeHead: (value: number) => { status = value; },
      end: (value: string) => { output = value; },
    };
    await handler(incoming as unknown as IncomingMessage, response as unknown as ServerResponse);
    return { status, body: JSON.parse(output), headers: replyHeaders };
  };
  const post = (query: string, headers: string[] = ['Content-Type', 'text/plain'], body: string | Buffer = json): Promise<{ status: number; body: { code?: string; details?: unknown }; headers: Record<string, string> }> =>
    dispatch(`/v1/events?${query}`, headers, Buffer.from(body));
  it('returns401 for plain without credentials and remains healthy', async () => {
    expect(await post('')).toMatchObject({ status: 401, body: { code: 'unauthorized' } });
    expect((await post(`pid=${publicId}`)).status).toBe(202);
  });
  it('detects repeated raw Content-Type fields despite a normalized header map', async () => {
    expect(await post(`pid=${publicId}`, ['Content-Type', 'text/plain', 'Content-Type', 'text/plain'])).toMatchObject({ status: 415, body: { code: 'unsupported_media_type' } });
  });
  it.each([Buffer.from([0xc3, 0x28]), Buffer.concat([Buffer.from([0xef, 0xbb, 0xbf]), Buffer.from(json)]), Buffer.from('{')])('returns controlled400 for invalid UTF-8/BOM/JSON then accepts another request %#', async bytes => {
    expect(await post(`pid=${publicId}`, undefined, bytes)).toMatchObject({ status: 400, body: { code: 'invalid_payload' } });
    expect((await post(`pid=${publicId}`)).status).toBe(202);
  });
  // Step 0 (ADR-0010 п. 2): raw query bytes after `?`, before credentials and decoding.
  const padded = (bytes: number, prefix: string): string => `${prefix}&pad=${'a'.repeat(bytes - prefix.length - '&pad='.length)}`;
  it('accepts a raw query of exactly 4096 bytes', async () => {
    const query = padded(4096, `pid=${publicId}`);
    expect(Buffer.byteLength(query)).toBe(4096);
    expect((await post(query)).status).toBe(202);
  });
  it.each([
    ['a public id', `pid=${publicId}`],
    ['a backend key in the tail', `pid=${publicId}&k=mlk_prod_sk_private_canary`],
    ['no credentials', 'x=1'],
  ])('answers 400 invalid_payload without details to a 4097-byte query with %s', async (_name, prefix) => {
    const query = prefix.includes('_sk_') ? `${padded(4097 - '&k=mlk_prod_sk_private_canary'.length, `pid=${publicId}`)}&k=mlk_prod_sk_private_canary` : padded(4097, prefix);
    expect(Buffer.byteLength(query)).toBe(4097);
    const result = await post(query);
    expect(result).toMatchObject({ status: 400, body: { code: 'invalid_payload' } });
    expect(result.body.details).toBeUndefined();
    expect(JSON.stringify(result)).not.toMatch(/private_canary/);
  });
  it('counts percent-encoded bytes as three before decoding', async () => {
    const prefix = `pid=${publicId}&v=`;
    const query = `${prefix}${'%41'.repeat(Math.ceil((4097 - prefix.length) / 3))}`;
    expect(Buffer.byteLength(query)).toBeGreaterThan(4096);
    expect((await post(query)).status).toBe(400);
  });
  it('answers a paused environment with 429 quota_exceeded and Retry-After 300 without reading the body', async () => {
    await dispatch('/control?test=paused-lookup', [], Buffer.from(JSON.stringify({ mode: 'paused' })));
    const result = await post(`test=paused-lookup&pid=${publicId}`, undefined, Buffer.from('{'));
    expect(result).toMatchObject({ status: 429, body: { code: 'quota_exceeded' }, headers: { 'Retry-After': '300' } });
  });
  it('does not reflect credentials in transport errors', async () => {
    const result = await post('pid=mlk_prod_sk_private_canary&dt=private_token');
    expect(result).toMatchObject({ status: 403, body: { code: 'wrong_key_type' } });
    expect(JSON.stringify(result)).not.toMatch(/private_canary|private_token/);
  });
  it.each([
    ['invalid UTF-8', Buffer.from([0xc3, 0x28]), ''],
    ['BOM', Buffer.concat([Buffer.from([0xef, 0xbb, 0xbf]), Buffer.from(json)]), ''],
    ['invalid JSON', Buffer.from('{'), ''],
    ['unknown diagnostic token', Buffer.from(json), '&dt=unknown'],
    ['diagnostic package', Buffer.from(JSON.stringify({ events: [event] })), '&dt=unknown'],
  ] as const)('returns410 before %s for a gone project', async (_name, bytes, diagnosticQuery) => {
    await dispatch('/control?test=gone-precedence', [], Buffer.from(JSON.stringify({ mode: 'gone' })));
    expect(await post(`test=gone-precedence&pid=${publicId}${diagnosticQuery}`, undefined, bytes)).toMatchObject({ status: 410, body: { code: 'project_unavailable' } });
  });
  for (const [mode, statusIndex] of [['accept', 0], ['diagnostic_accept', 1]] as const) {
    it.each([
      ['pid', `pid=${publicId}`, ['Content-Type', 'text/plain'], [202, 202]],
      ['pid+dt', `pid=${publicId}&dt=unknown`, ['Content-Type', 'text/plain'], [400, 202]],
      ['pid+diagnostic header', `pid=${publicId}`, ['Content-Type', 'text/plain', 'X-Metrilark-Diagnostic', 'unknown'], [400, 400]],
      ['pid+both tokens', `pid=${publicId}&dt=unknown`, ['Content-Type', 'text/plain', 'X-Metrilark-Diagnostic', 'unknown'], [400, 400]],
      ['project header', '', ['Content-Type', 'application/json', 'X-Metrilark-Project', publicId], [202, 202]],
      ['project header+dt', 'dt=unknown', ['Content-Type', 'application/json', 'X-Metrilark-Project', publicId], [400, 202]],
      ['project header+diagnostic header', '', ['Content-Type', 'application/json', 'X-Metrilark-Project', publicId, 'X-Metrilark-Diagnostic', 'unknown'], [400, 400]],
      ['project header+both tokens', 'dt=unknown', ['Content-Type', 'application/json', 'X-Metrilark-Project', publicId, 'X-Metrilark-Diagnostic', 'unknown'], [400, 400]],
      ['Bearer', '', ['Content-Type', 'application/json', 'Authorization', bearer.authorization], [202, 202]],
      ['Bearer+dt', 'dt=unknown', ['Content-Type', 'application/json', 'Authorization', bearer.authorization], [400, 400]],
      ['Bearer+diagnostic header', '', ['Content-Type', 'application/json', 'Authorization', bearer.authorization, 'X-Metrilark-Diagnostic', 'unknown'], [400, 202]],
      ['Bearer+both tokens', 'dt=unknown', ['Content-Type', 'application/json', 'Authorization', bearer.authorization, 'X-Metrilark-Diagnostic', 'unknown'], [400, 400]],
    ] as const)(`${mode}: diagnostic channels %s`, async (_name, query, headers, statuses) => {
      await dispatch(`/control?test=diagnostic-${mode}`, [], Buffer.from(JSON.stringify({ mode })));
      const expectedStatus = statuses[statusIndex];
      expect(await post(`test=diagnostic-${mode}&${query}`, [...headers])).toMatchObject({ status: expectedStatus, ...(expectedStatus === 400 ? { body: { code: 'diagnostic_token_invalid' } } : {}) });
    });
  }
  it.each([
    ['pid with diagnostic header', `pid=${publicId}`, ['X-Metrilark-Diagnostic', 'unknown']],
    ['project header with diagnostic header', '', ['X-Metrilark-Project', publicId, 'X-Metrilark-Diagnostic', 'unknown']],
    ['Bearer with dt', 'dt=unknown', ['Authorization', bearer.authorization]],
  ] as const)('returns415 before incompatible %s and gone lookup', async (_name, query, headers) => {
    await dispatch('/control?test=diagnostic-mismatch', [], Buffer.from(JSON.stringify({ mode: 'gone' })));
    expect(await post(`test=diagnostic-mismatch&${query}`, ['Content-Type', 'application/xml', ...headers], '{')).toMatchObject({ status: 415, body: { code: 'unsupported_media_type' } });
  });
  it.each([
    ['pid + diagnostic header + XML', 'accept', `pid=${publicId}`, ['Content-Type', 'application/xml', 'X-Metrilark-Diagnostic', 'unknown'], 415, 'unsupported_media_type'],
    ['Bearer + dt + text/plain', 'accept', 'dt=unknown', ['Content-Type', 'text/plain', 'Authorization', bearer.authorization], 415, 'unsupported_media_type'],
    ['gone + pid + diagnostic header + text/plain', 'gone', `pid=${publicId}`, ['Content-Type', 'text/plain', 'X-Metrilark-Diagnostic', 'unknown'], 410, 'project_unavailable'],
    ['gone + Bearer + dt + JSON', 'gone', 'dt=unknown', ['Content-Type', 'application/json', 'Authorization', bearer.authorization], 410, 'project_unavailable'],
  ] as const)('diagnostic compatibility precedence: %s', async (_name, mode, query, headers, status, code) => {
    await dispatch('/control?test=diagnostic-precedence', [], Buffer.from(JSON.stringify({ mode })));
    expect(await post(`test=diagnostic-precedence&${query}`, [...headers])).toMatchObject({ status, body: { code } });
  });
  it('rejects backend diagnostic packages like public diagnostic packages', async () => {
    await dispatch('/control?test=backend-diagnostic', [], Buffer.from(JSON.stringify({ mode: 'diagnostic_accept' })));
    expect(await post('test=backend-diagnostic', ['Content-Type', 'application/json', 'Authorization', bearer.authorization, 'X-Metrilark-Diagnostic', 'accepted'], JSON.stringify({ events: [event] }))).toMatchObject({ status: 400, body: { code: 'diagnostic_token_invalid' } });
  });
  it.each([
    ['wrong prefix', 'pid=mlk_prod_sk_mock&pid=second&dt=one&dt=two', ['Content-Type', 'application/xml', 'Authorization', bearer.authorization], 403, 'wrong_key_type'],
    ['no credentials', 'dt=one&dt=two', ['Content-Type', 'application/xml', 'X-Metrilark-Diagnostic', 'unknown'], 401, 'unauthorized'],
    ['pid+project', `pid=${publicId}`, ['Content-Type', 'application/xml', 'X-Metrilark-Project', publicId], 400, 'invalid_payload'],
    ['pid+Bearer', `pid=${publicId}`, ['Content-Type', 'application/xml', 'Authorization', bearer.authorization], 400, 'invalid_payload'],
    ['project+Bearer', '', ['Content-Type', 'application/json', 'X-Metrilark-Project', publicId, 'Authorization', bearer.authorization], 400, 'invalid_payload'],
    ['repeated pid', `pid=${publicId}&pid=second`, ['Content-Type', 'application/xml'], 400, 'invalid_payload'],
    ['repeated dt', `pid=${publicId}&dt=one&dt=two`, ['Content-Type', 'application/xml'], 400, 'diagnostic_token_invalid'],
    ['pid+JSON', `pid=${publicId}`, ['Content-Type', 'application/json'], 415, 'unsupported_media_type'],
    ['project+plain', '', ['Content-Type', 'text/plain', 'X-Metrilark-Project', publicId], 415, 'unsupported_media_type'],
    ['Bearer+plain', '', ['Content-Type', 'text/plain', 'Authorization', bearer.authorization], 415, 'unsupported_media_type'],
    ['repeated Content-Type', `pid=${publicId}`, ['Content-Type', 'text/plain', 'Content-Type', 'text/plain'], 415, 'unsupported_media_type'],
    ['Content-Encoding', `pid=${publicId}`, ['Content-Type', 'text/plain', 'Content-Encoding', 'identity'], 415, 'unsupported_media_type'],
  ] as const)('checks %s before gone lookup and invalid body', async (_name, query, headers, status, code) => {
    await dispatch('/control?test=early-errors', [], Buffer.from(JSON.stringify({ mode: 'gone' })));
    expect(await post(`test=early-errors&${query}`, [...headers], '{')).toMatchObject({ status, body: { code } });
  });
  it.each([
    [`pid=${publicId}&dt=unknown`, ['Content-Type', 'text/plain']],
    ['dt=unknown', ['Content-Type', 'application/json', 'X-Metrilark-Project', publicId]],
    ['', ['Content-Type', 'application/json', 'Authorization', bearer.authorization, 'X-Metrilark-Diagnostic', 'unknown']],
  ] as const)('returns410 before token checks on a compatible diagnostic channel %#', async (query, headers) => {
    await dispatch('/control?test=gone-diagnostics', [], Buffer.from(JSON.stringify({ mode: 'gone' })));
    expect(await post(`test=gone-diagnostics&${query}`, [...headers], '{')).toMatchObject({ status: 410, body: { code: 'project_unavailable' } });
  });
  it('accepts dt on fetch and beacon-shaped requests, still rejects packages', async () => {
    await dispatch('/control', [], Buffer.from(JSON.stringify({ mode: 'diagnostic_accept' })));
    const query = `pid=${publicId}&dt=mlk_prod_dt_00000000000000000000000000000test`;
    expect((await post(query)).status).toBe(202);
    expect((await post(query, ['Content-Type', 'text/plain;charset=UTF-8', 'Sec-Fetch-Mode', 'no-cors'])).status).toBe(202);
    expect(await post(query, undefined, JSON.stringify({ events: [event] }))).toMatchObject({ status: 400, body: { code: 'diagnostic_token_invalid' } });
    expect(diagnosticError(true, event, true)).toBeUndefined();
  });
});
