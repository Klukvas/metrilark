import { createServer } from 'node:http';
import { readFile } from 'node:fs/promises';
import { diagnosticChannelError, diagnosticError, parsePayload, rawQueryTooLong, transportError, validateResponse } from './mock-contract.mjs';
import { createHash } from 'node:crypto';
import { pathToFileURL } from 'node:url';
const states = new Map();
const stateFor = id => { if (!states.has(id)) states.set(id, { mode: 'accept', requests: [], known: new Map() }); return states.get(id); };
const headers = { 'Access-Control-Allow-Origin': '*', 'Access-Control-Expose-Headers': 'Retry-After, X-Request-Id', 'Cache-Control': 'no-store' };
const readBody = async request => { const chunks = []; for await (const chunk of request) chunks.push(chunk); return Buffer.concat(chunks); };
export const createMockServer = () => createServer(async (request, response) => {
  const url = new URL(request.url, `http://localhost:${request.socket.localPort}`);
  const id = url.searchParams.get('test') ?? 'default'; const state = stateFor(id);
  const reply = (status, body) => { if (url.pathname === '/v1/events') validateResponse(status, body); response.writeHead(status, { ...headers, 'Content-Type': 'application/json', 'X-Request-Id': '01900000-0000-7000-8000-000000000001' }); response.end(JSON.stringify(body)); };
  if (url.pathname === '/health') return reply(200, {});
  if (url.pathname === '/control') {
    if (request.method === 'POST') { const config = JSON.parse(await readBody(request)); state.mode = config.mode === 'recover' ? 'accept' : config.mode; if (config.mode !== 'recover') { state.requests = []; state.known = new Map(); } }
    return reply(200, { mode: state.mode, requests: state.requests });
  }
  if (url.pathname === '/v1/events') {
    if (request.method === 'OPTIONS') {
      state.requests.push({ method: 'OPTIONS', origin: request.headers.origin, headers: request.headers });
      response.writeHead(204, { ...headers, 'Access-Control-Allow-Methods': 'POST', 'Access-Control-Allow-Headers': 'Content-Type, X-Metrilark-Project', 'Access-Control-Max-Age': '7200' }); return response.end();
    }
    if (rawQueryTooLong(request.url)) return reply(400, { code: 'invalid_payload', message: 'Invalid payload', request_id: 'mock' });
    const failure = transportError(request.headers, url.searchParams, request.rawHeaders);
    if (failure) return reply(failure.status, { code: failure.code, message: failure.code === 'wrong_key_type' ? 'Отзовите ключ' : 'Invalid request', request_id: 'mock' });
    const metadata = { method: request.method, origin: request.headers.origin, headers: request.headers, query: Object.fromEntries(url.searchParams) };
    if (state.mode === 'gone') {
      // The lookup refusal precedes body reads; retain only arrival metadata for the harness.
      state.requests.push(metadata);
      return reply(410, { code: 'project_unavailable', message: 'Unavailable', request_id: 'mock' });
    }
    if (state.mode === 'paused') {
      // An environment pause is decided on lookup: no byte of the body is read (2-24).
      state.requests.push(metadata);
      response.setHeader('Retry-After', '300');
      return reply(429, { code: 'quota_exceeded', message: 'Quota', request_id: 'mock' });
    }
    const channelFailure = diagnosticChannelError(request.headers, url.searchParams);
    if (channelFailure) return reply(400, channelFailure);
    let payload;
    try { payload = parsePayload(await readBody(request)); }
    catch { return reply(400, { code: 'invalid_payload', message: 'Invalid payload', request_id: 'mock' }); }
    const { raw, body } = payload;
    state.requests.push({ ...metadata, raw, body });
    const hasDiagnosticToken = url.searchParams.has('dt') || request.headers['x-metrilark-diagnostic'] !== undefined;
    const diagnosticFailure = diagnosticError(hasDiagnosticToken, body, state.mode === 'diagnostic_accept');
    if (diagnosticFailure) return reply(400, diagnosticFailure);
    if (state.mode === 'drop') return request.socket.destroy();
    if (state.mode === 'delay') await new Promise(resolve => setTimeout(resolve, 2_000));
    if (state.mode === 'quota') { response.setHeader('Retry-After', '300'); return reply(429, { code: 'quota_exceeded', message: 'Quota', request_id: 'mock' }); }
    if (state.mode === 'rate') { response.setHeader('Retry-After', '1'); return reply(429, { code: 'rate_limited', message: 'Slow down', request_id: 'mock' }); }
    // 5 s is the overload class of ADR-0002 §10; the server adds the ±20 % jitter.
    if (state.mode === 'unavailable') { response.setHeader('Retry-After', '5'); return reply(503, { code: 'temporarily_unavailable', message: 'Later', request_id: 'mock' }); }
    const events = body.events ?? [body];
    const results = events.map((event, index) => {
      const origin = request.headers.origin;
      const urlHost = event.url ? new URL(event.url).hostname : undefined;
      const originHost = origin && origin !== 'null' ? new URL(origin).hostname : undefined;
      if (urlHost && urlHost !== 'localhost' || originHost && originHost !== 'localhost') return { index, event_id: event.event_id, status: 'rejected', code: 'hostname_not_allowed' };
      const fingerprint = createHash('sha256').update(JSON.stringify(event)).digest('hex'); const previous = state.known.get(event.event_id);
      if (previous) return { index, event_id: event.event_id, status: previous === fingerprint ? 'duplicate' : 'conflict', ...(previous === fingerprint ? {} : { code: 'event_conflict' }) };
      state.known.set(event.event_id, fingerprint); return { index, event_id: event.event_id, status: 'accepted' };
    });
    return reply(202, { results });
  }
  if (url.pathname.startsWith('/dist/') || url.pathname.startsWith('/js/')) {
    if (!/^\/(?:dist\/index\.js|js\/(?:v0\.1\.0\/)?script\.js)$/.test(url.pathname)) return reply(404, {});
    try { const bytes = await readFile(new URL(url.pathname.startsWith('/js/') ? `../dist${url.pathname}` : `..${url.pathname}`, import.meta.url)); response.writeHead(200, { ...headers, 'Content-Type': 'text/javascript; charset=utf-8', 'Cross-Origin-Resource-Policy': 'cross-origin', 'X-Content-Type-Options': 'nosniff' }); return response.end(bytes); } catch { return reply(404, {}); }
  }
  response.writeHead(200, { 'Content-Type': 'text/html', ...headers, 'Referrer-Policy': 'no-referrer' });
  response.end(`<!doctype html><meta charset="utf-8"><title>SDK mock preparation</title><script type="module">
    import { createTracker } from '/dist/index.js';
    window.notices = []; window.ready = false;
    window.makeTracker = (mode = 'manual') => createTracker({ project: 'mlk_prod_pk_00000000000000000000000000000test', endpoint: 'http://localhost:3185/v1/events', mode, onResult: notice => window.notices.push(notice) });
    window.tracker = window.makeTracker(${JSON.stringify(url.searchParams.get('mode') ?? 'manual')}); window.ready = true;
  </script>`);
});
if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) {
  const server = createMockServer();
  // Isolated test IDs are encoded in fetch/beacon URLs by the harness, not SDK config.
  server.listen(3184, 'localhost');
  const ingest = createServer((request, response) => server.emit('request', request, response)); ingest.listen(3185, 'localhost');
  for (const signal of ['SIGINT', 'SIGTERM']) process.on(signal, () => { server.close(); ingest.close(); });
}
