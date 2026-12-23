import { readFileSync } from 'node:fs';
// Intentionally small extractor for the checked-in YAML schema sections we use. Fail closed
// when the OpenAPI shape changes; this is no general YAML/OpenAPI implementation.
const openapi = readFileSync(new URL('../../../docs/contracts/api.openapi.yaml', import.meta.url), 'utf8');
const component = name => {
  const match = openapi.match(new RegExp(`^    ${name}:\\n([\\s\\S]*?)(?=^    [A-Za-z][A-Za-z0-9_]*:|$(?![\\s\\S]))`, 'm'));
  if (!match) throw new Error(`Missing OpenAPI schema ${name}`); return match[1];
};
// Pin the transport subset as well as the response enums: a source shape/contract change
// must be reviewed instead of silently leaving the mock on an older transport contract.
export function extractTransportContract(source) {
  const operation = source.match(/^      operationId: ingestEvents\n([\s\S]*?)(?=^  \/|^components:)/m)?.[1];
  const query = source.match(/^    publicProjectIdQuery:\n([\s\S]*?)(?=^    [A-Za-z])/m)?.[1];
  const content = operation?.match(/^      requestBody:\n[\s\S]*?^        content:\n([\s\S]*?)(?=^      responses:)/m)?.[1];
  const mediaTypes = [...(content ?? '').matchAll(/^          ([a-z]+\/[a-z]+):$/gm)].map(match => match[1]);
  const required = [
    '0. Проверить длину сырой query после ? в байтах, до percent-decoding',
    '429 quota_exceeded с Retry-After: 300, неотличимый от обычной',
    'text/plain разрешён для любой браузерной отправки.',
    '1. Проверить литеральный префикс ВСЕХ переданных учётных данных,',
    '2. Нет учётных данных — 401 unauthorized, в том числе text/plain',
    '3. Конфликт каналов pid + X-Metrilark-Project, pid + Authorization',
    'повтор dt — 400 diagnostic_token_invalid.',
    '4. Неподдерживаемые media type/параметры/пара авторизации и типа —',
    '5. Только затем формат/CRC и поиск ключа: 401/410',
    'Невалидный UTF-8, BOM и невалидный JSON — 400 invalid_payload.',
    'несколько\n        полей Content-Type — 415 unsupported_media_type.',
    'отсутствующее или неверное значение учитывается как `unknown`.',
  ];
  const responses = [...(operation ?? '').matchAll(/^        '(\d+)':/gm)].map(match => Number(match[1]));
  if (!operation || !content || !query?.includes('in: query\n      name: pid') || !query.includes('для любой отправки') ||
      mediaTypes.join(',') !== 'application/json,text/plain' ||
      !content.includes('авторизация — только publicProjectIdQuery.') ||
      !content.includes('Bare text/plain или единственный charset=utf-8;') ||
      !operation.includes('- publicProjectId: []\n        - publicProjectIdQuery: []\n        - backendKey: []') ||
      ![400, 401, 403, 415].every(status => responses.includes(status)) ||
      !required.every(fragment => operation.includes(fragment))) throw new Error('OpenAPI transport extractor needs review');
  return { mediaTypes };
}
const transport = extractTransportContract(openapi);
const ingest = component('IngestResult'); const error = component('Error');
const statuses = ingest.match(/enum: \[([^\]]+)\]/)?.[1].split(',').map(value => value.trim());
const codes = [...error.slice(error.indexOf('        code:'), error.indexOf('        message:')).matchAll(/^            - ([a-z_0-9]+)$/gm)].map(match => match[1]);
const resultKeys = [...ingest.matchAll(/^              ([a-z_]+):/gm)].map(match => match[1]);
if (!statuses?.length || !codes.length || !resultKeys.includes('event_id') || !ingest.includes('required: [index, status]')) throw new Error('OpenAPI mock extractor needs review');
export function validateResponse(status, body) {
  if (status === 202) {
    if (Object.keys(body).some(key => !['results', 'batch_id'].includes(key)) || !Array.isArray(body.results) || body.results.length > 100) throw new Error('Invalid IngestResult mock');
    for (const result of body.results) {
      if (Object.keys(result).some(key => !resultKeys.includes(key)) || !Number.isInteger(result.index) || result.index < 0 || !statuses.includes(result.status) || result.code && !codes.includes(result.code)) throw new Error('Mock result diverges from OpenAPI');
    }
  } else if (status >= 400) {
    if (!codes.includes(body.code) || typeof body.message !== 'string' || typeof body.request_id !== 'string' || Object.keys(body).some(key => !['code', 'message', 'request_id', 'scope', 'details'].includes(key))) throw new Error('Mock Error diverges from OpenAPI');
  }
}
/** OpenAPI ingestEvents: diagnostics accept one raw event, never a package. */
export function diagnosticError(hasToken, body, acceptsToken = false) {
  if (!hasToken) return undefined;
  const isPackage = typeof body !== 'object' || body === null || Array.isArray(body) || 'events' in body;
  if (isPackage || !acceptsToken) return { code: 'diagnostic_token_invalid', message: isPackage ? 'Diagnostic packages are forbidden' : 'Unknown diagnostic token', request_id: 'mock' };
  return undefined;
}

/** Diagnostic channel compatibility is checked only after transport and project lookup. */
export function diagnosticChannelError(headers, parameters) {
  const hasBackendKey = headers.authorization !== undefined;
  if ((parameters.has('dt') && hasBackendKey) || (headers['x-metrilark-diagnostic'] !== undefined && !hasBackendKey)) return { code: 'diagnostic_token_invalid', message: 'Incompatible diagnostic channel', request_id: 'mock' };
  return undefined;
}

/** OpenAPI ingestEvents: transport checks precede body parsing and key lookup. */
/** Step 0 of ingestEvents: raw query bytes after `?`, before any decoding or credential check. */
export const RAW_QUERY_LIMIT = 4096;
export function rawQueryTooLong(requestTarget) {
  const start = requestTarget.indexOf('?');
  // Node keeps the request target as received, one char per byte, so latin1 counts bytes.
  return start >= 0 && Buffer.byteLength(requestTarget.slice(start + 1), 'latin1') > RAW_QUERY_LIMIT;
}
export function transportError(headers, parameters, rawHeaders = []) {
  const pids = parameters.getAll('pid');
  const values = name => rawHeaders.length
    ? rawHeaders.flatMap((value, index) => index % 2 === 0 && value.toLowerCase() === name ? [rawHeaders[index + 1]] : [])
    : headers[name] === undefined ? [] : Array.isArray(headers[name]) ? headers[name] : [headers[name]];
  const projects = values('x-metrilark-project'); const authorizations = values('authorization');
  const wrongPublicChannel = value => /^mlk_(prod|stg)_sk_/.test(value);
  const wrongBearerChannel = value => /^mlk_(prod|stg)_pk_/.test(value.match(/^Bearer[ \t]+(.+)$/i)?.[1] ?? '');
  if ([...pids, ...projects].some(wrongPublicChannel) || authorizations.some(wrongBearerChannel)) return { status: 403, code: 'wrong_key_type' };
  if (!pids.length && !projects.length && !authorizations.length) return { status: 401, code: 'unauthorized' };
  if (Number(pids.length > 0) + Number(projects.length > 0) + Number(authorizations.length > 0) > 1 || pids.length > 1) return { status: 400, code: 'invalid_payload' };
  if (parameters.getAll('dt').length > 1) return { status: 400, code: 'diagnostic_token_invalid' };
  const contentTypes = values('content-type');
  const match = contentTypes.length === 1 && contentTypes[0].match(/^[ \t]*(text\/plain|application\/json)(?:[ \t]*;[ \t]*charset[ \t]*=[ \t]*(?:"utf-8"|utf-8))?[ \t]*$/i);
  const mediaType = match && match[0] === contentTypes[0] ? match[1].toLowerCase() : undefined;
  if (values('content-encoding').length || !transport.mediaTypes.includes(mediaType) ||
      (pids.length ? mediaType !== 'text/plain' : mediaType !== 'application/json')) return { status: 415, code: 'unsupported_media_type' };
  return undefined;
}

/** Decode bytes once, fatally: replacement characters must not hide invalid UTF-8. */
export function parsePayload(bytes) {
  const raw = new TextDecoder('utf-8', { fatal: true, ignoreBOM: true }).decode(bytes);
  if (raw.startsWith('\uFEFF')) throw new Error('Invalid payload');
  const body = JSON.parse(raw);
  if (typeof body !== 'object' || body === null || Array.isArray(body)) throw new Error('Invalid payload');
  return { raw, body };
}
