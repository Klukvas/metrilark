import { expect, test, type APIRequestContext, type Page } from '@playwright/test';
import type { Tracker } from '../src/index';
import type { Notice } from '../src/types';
import { assertPlainUtf8ContentType } from '../test/content-type';
declare global { interface Window { tracker: Tracker; notices: Notice[]; ready: boolean; makeTracker: (mode?: string) => Tracker } }
type Record = { method: string; origin?: string; headers: { cookie?: string; referer?: string; 'content-type'?: string; 'x-metrilark-project'?: string }; query: { pid?: string; sdk?: string; dt?: string }; raw: string; body: { events: { event_id: string; name: string; url: string }[] } };
const state = async (request: APIRequestContext): Promise<Record[]> => (await (await request.get('http://localhost:3185/control')).json()).requests;
const posts = async (request: APIRequestContext): Promise<Record[]> => (await state(request)).filter(record => record.method === 'POST');
const mode = async (request: APIRequestContext, value: string): Promise<void> => { await request.post('http://localhost:3185/control', { data: { mode: value } }); };
const open = async (page: Page, path = '/'): Promise<void> => { await page.goto(path); await page.waitForFunction(() => window.ready); };
test.beforeEach(async ({ request }) => { await mode(request, 'accept'); });
test('manual mode, URL cleanup, credential omission and zero-preflight simple CORS', async ({ page, request, context }) => {
  await context.addCookies([{ name: 'canary', value: 'private', domain: 'localhost', path: '/' }]);
  await open(page, '/orders/123456?email=secret@example.com&utm_source=ad#fragment');
  expect(await posts(request)).toHaveLength(0);
  await page.evaluate(async () => { window.tracker.track('purchase', { plan: 'pro', customer_email: 'private@example.com' }); await window.tracker.flush(); });
  await expect.poll(async () => (await posts(request)).length).toBe(1);
  const record = (await posts(request))[0]; expect(record?.headers.cookie).toBeUndefined(); expect(record?.headers.referer).toBeUndefined();
  assertPlainUtf8ContentType(record?.headers['content-type']); expect(record?.headers['x-metrilark-project']).toBeUndefined(); expect(record?.query.sdk).toBe('browser/0.2.1'); expect(record?.query.pid).toBe('mlk_prod_pk_00000000000000000000000000000test');
  expect(record?.body.events[0]?.url).toBe('https://localhost/orders/:id?utm_source=ad'); expect(record?.raw).not.toContain('private');
  expect((await state(request)).filter(record => record.method === 'OPTIONS')).toHaveLength(0);
});
test('ordinary navigation and SPA push/replace/popstate pageviews', async ({ page, request }) => {
  await open(page, '/?mode=auto');
  await page.evaluate(async () => { await window.tracker.flush(); history.pushState({}, '', '/pricing'); history.replaceState({}, '', '/plans'); await window.tracker.flush(); });
  await expect.poll(async () => (await posts(request)).flatMap(record => record.body.events).length).toBe(3);
  await page.goBack(); await page.waitForFunction(() => window.ready); await page.evaluate(() => window.tracker.flush());
  // Initial load, push, replace and the popstate of goBack: exactly four, a duplicate would show.
  await expect.poll(async () => (await posts(request)).flatMap(record => record.body.events).length).toBe(4);
  await page.goto('/second?mode=auto'); await page.waitForFunction(() => window.ready); await page.evaluate(() => window.tracker.flush());
  expect((await posts(request)).flatMap(record => record.body.events).some(event => event.url.endsWith('/second'))).toBe(true);
});
test('multiple tabs keep independent IDs and page stop flags', async ({ page, context, request }) => {
  const second = await context.newPage(); await open(page); await open(second);
  const ids = await Promise.all([page, second].map(tab => tab.evaluate(async () => { const id = window.tracker.track('click'); await window.tracker.flush(); return id; })));
  expect(ids[0]).not.toBe(ids[1]); expect((await posts(request)).flatMap(record => record.body.events).map(event => event.event_id).sort()).toEqual([...ids].sort());
});
test('offline retries keep ID and recover without persistence', async ({ page, context, request }) => {
  await open(page); await context.setOffline(true); const id = await page.evaluate(async () => { const id = window.tracker.track('offline'); await window.tracker.flush(); return id; });
  await context.setOffline(false); await expect.poll(async () => (await posts(request)).flatMap(record => record.body.events).some(event => event.event_id === id), { timeout: 10000 }).toBe(true);
  expect(await page.evaluate(() => ({ local: localStorage.length, session: sessionStorage.length }))).toEqual({ local: 0, session: 0 });
});
for (const failure of ['gone', 'quota', 'paused']) test(`${failure} clears pending queue and stops until reload`, async ({ page, request }) => {
  await mode(request, failure); await open(page);
  await page.evaluate(async () => { window.tracker.track('one'); window.tracker.track('two'); await window.tracker.flush(); window.tracker.track('three'); await window.tracker.flush(); });
  expect(await posts(request)).toHaveLength(1); expect(await page.evaluate(() => window.notices.every(notice => notice.status === 'stopped'))).toBe(true);
  await mode(request, 'accept'); await page.reload(); await page.waitForFunction(() => window.ready); await page.evaluate(async () => { window.tracker.track('after_reload'); await window.tracker.flush(); });
  expect((await posts(request))[0]?.body.events[0]?.name).toBe('after_reload');
});
test('diagnostic fragment becomes dt once and ordinary sending continues after400', async ({ page, request }) => {
  await page.addInitScript(() => history.replaceState({ diagnosticState: 'preserved' }, ''));
  await open(page, '/#tab=details&mlk_diag=mlk_prod_dt_00000000000000000000000000000test&anchor=keep');
  expect(await page.evaluate(() => ({ hash: location.hash, state: history.state }))).toEqual({ hash: '#tab=details&anchor=keep', state: { diagnosticState: 'preserved' } });
  await page.evaluate(async () => { await window.tracker.flush(); window.tracker.track('ordinary'); await window.tracker.flush(); });
  const records = await posts(request); expect(records).toHaveLength(2); expect(records[0]?.query.dt).toBe('mlk_prod_dt_00000000000000000000000000000test'); expect(records[0]?.body).not.toHaveProperty('events'); expect(records[1]?.query.dt).toBeUndefined(); expect(records.map(record => record.raw).join('')).not.toContain('mlk_diag');
});
test('real navigation pagehide sends one plain beacon, same ID within limits', async ({ page, request }) => {
  await open(page); const id = await page.evaluate(() => window.tracker.track('leaving')); await page.goto('about:blank');
  await expect.poll(async () => (await posts(request)).length).toBe(1); const record = (await posts(request))[0];
  expect(record?.query.dt).toBeUndefined(); expect(record?.query.pid).toBe('mlk_prod_pk_00000000000000000000000000000test'); expect(record?.query.sdk).toBe('browser/0.2.1'); assertPlainUtf8ContentType(record?.headers['content-type']); expect(record?.body.events[0]?.event_id).toBe(id); expect(Buffer.byteLength(record?.raw ?? '')).toBeLessThanOrEqual(60000);
});
test('time on page: a SPA transition and a real navigation report the visible time of their pageviews', async ({ page, request }) => {
  await open(page, '/?mode=auto'); await page.waitForTimeout(1_200);
  await page.evaluate(async () => { history.pushState({}, '', '/second'); await window.tracker.flush(); });
  await page.waitForTimeout(1_200); await page.evaluate(() => window.tracker.track('leaving')); await page.goto('about:blank');
  await expect.poll(async () => (await posts(request)).flatMap(record => record.body.events).length).toBe(5);
  const records = await posts(request); const events = records.flatMap(record => record.body.events);
  const pageviews = events.filter(event => event.name === 'pageview'); const reports = events.filter(event => event.name === 'engagement');
  expect(reports.map(report => report.pageview_id)).toEqual(pageviews.map(event => event.event_id));
  for (const report of reports) { expect(report.engaged_ms).toBeGreaterThanOrEqual(1_000); expect(report.engaged_ms).toBeLessThan(10_000); expect(report).not.toHaveProperty('url'); }
  expect(records.at(-1)?.body.events.map(event => event.name)).toEqual(['leaving', 'engagement']);
});
test('real tab close emits a single unconfirmed beacon', async ({ page, request }) => {
  await open(page); const id = await page.evaluate(() => window.tracker.track('tab_close')); await page.close({ runBeforeUnload: true });
  await expect.poll(async () => (await posts(request)).length, { timeout: 5000 }).toBe(1);
  const record = (await posts(request))[0]; expect(record?.query.dt).toBeUndefined(); expect(record?.query.pid).toBe('mlk_prod_pk_00000000000000000000000000000test'); expect(record?.body.events[0]?.event_id).toBe(id);
});
test('sandboxed opaque origin sends Origin:null, mock accepts CORS and URL host', async ({ page, request }) => {
  await open(page); await page.evaluate(() => { window.tracker.destroy(); const frame = document.createElement('iframe'); frame.sandbox.add('allow-scripts'); frame.src = '/opaque'; document.body.append(frame); });
  const frame = page.frames().find(frame => frame.url().endsWith('/opaque')) ?? await new Promise<import('@playwright/test').Frame>(resolve => page.once('framenavigated', resolve));
  await frame.waitForFunction(() => window.ready); await frame.evaluate(async () => { window.tracker.track('opaque'); await window.tracker.flush(); });
  await expect.poll(async () => (await posts(request)).length).toBe(1); expect((await posts(request))[0]?.origin).toBe('null'); expect((await state(request)).filter(record => record.method === 'OPTIONS')).toHaveLength(0);
});
for (const failure of ['drop', 'delay', 'unavailable', 'rate']) test(`fault injection ${failure} is exercised and recovery keeps IDs`, async ({ page, request }) => {
  await mode(request, failure); await open(page); const id = await page.evaluate(() => { const id = window.tracker.track('fault'); void window.tracker.flush(); return id; });
  await expect.poll(async () => (await posts(request)).length).toBeGreaterThanOrEqual(1);
  if (failure !== 'delay') await mode(request, 'accept');
  await expect.poll(async () => page.evaluate(() => window.notices.some(notice => notice.status === 'accepted' || notice.status === 'duplicate')), { timeout: 12000 }).toBe(true);
  expect((await posts(request)).flatMap(record => record.body.events).every(event => event.event_id === id)).toBe(true);
});
test('published-path artifacts load with SRI and required headers from mock distribution', async ({ page, request }) => {
  const manifest = await import('../dist/manifest.json', { with: { type: 'json' } });
  await open(page); await page.evaluate(() => window.tracker.destroy());
  for (const path of ['/js/script.js', '/js/v0.2.1/script.js']) {
    const response = await request.get(path); expect(response.headers()['cross-origin-resource-policy']).toBe('cross-origin'); expect(response.headers()['access-control-allow-origin']).toBe('*');
    const loaded = await page.evaluate(async ({ path, integrity }) => {
      const script = document.createElement('script'); script.src = `http://localhost:3185${path}`; script.integrity = integrity; script.crossOrigin = 'anonymous';
      return await new Promise(resolve => { script.onload = () => resolve(true); script.onerror = () => resolve(false); document.head.append(script); });
    }, { path, integrity: manifest.default.integrity });
    expect(loaded).toBe(true);
  }
});
test('Origin:null equals absent only for origin check; URL and non-null origin still filter', async ({ request }) => {
  const submit = async (origin: string | undefined, url: string) => {
    const response = await request.post('http://localhost:3185/v1/events', { headers: { ...(origin ? { Origin: origin } : {}), 'X-Metrilark-Project': 'mlk_prod_pk_00000000000000000000000000000test' }, data: { events: [{ schema_version: 1, event_id: `negative_${crypto.randomUUID()}`, name: 'pageview', occurred_at: new Date().toISOString(), url }] } });
    return (await response.json()).results[0];
  };
  expect((await submit('null', 'http://localhost/page')).status).toBe('accepted');
  expect((await submit(undefined, 'http://localhost/page')).status).toBe('accepted');
  expect((await submit('null', 'https://attacker.example/page')).code).toBe('hostname_not_allowed');
  expect((await submit('https://attacker.example', 'http://localhost/page')).code).toBe('hostname_not_allowed');
});

test('pagehide discards pending diagnostic and sends only ordinary events without dt', async ({ page, request }) => {
  await open(page, '/#mlk_diag=mlk_prod_dt_00000000000000000000000000000test'); await page.evaluate(() => window.tracker.track('ordinary')); await page.goto('about:blank');
  await expect.poll(async () => (await posts(request)).length).toBe(1);
  const record = (await posts(request))[0]; expect(record?.query.dt).toBeUndefined(); expect(record?.query.pid).toBe('mlk_prod_pk_00000000000000000000000000000test');
  assertPlainUtf8ContentType(record?.headers['content-type']); expect(record?.body.events).toHaveLength(1); expect(record?.body.events[0]?.name).toBe('ordinary');
});
test('mock rejects diagnostic packages including a single-event envelope', async ({ request }) => {
  await mode(request, 'diagnostic_accept');
  const event = { schema_version: 1, event_id: crypto.randomUUID(), name: 'pageview', occurred_at: new Date().toISOString(), url: 'https://localhost/' };
  const endpoint = 'http://localhost:3185/v1/events?pid=mlk_prod_pk_00000000000000000000000000000test&dt=mlk_prod_dt_00000000000000000000000000000test';
  const single = await request.post(endpoint, { headers: { 'Content-Type': 'text/plain;charset=UTF-8' }, data: JSON.stringify(event) }); expect(single.status()).toBe(202);
  const batch = await request.post(endpoint, { headers: { 'Content-Type': 'text/plain;charset=UTF-8' }, data: JSON.stringify({ events: [event] }) }); expect(batch.status()).toBe(400); expect((await batch.json()).code).toBe('diagnostic_token_invalid');
});

for (const scenario of [
  { mode: 'accept', status: 202, retryAfter: null },
  { mode: 'rate', status: 429, retryAfter: '1' },
  { mode: 'gone', status: 410, retryAfter: null },
  { mode: 'quota', status: 429, retryAfter: '300' },
  { mode: 'paused', status: 429, retryAfter: '300' },
  { mode: 'unavailable', status: 503, retryAfter: '5' },
]) test(`JavaScript reads CORS ${scenario.status}/${scenario.mode} and exposed response headers`, async ({ page, request }) => {
  await mode(request, scenario.mode); await open(page);
  const readable = await page.evaluate(async () => {
    const response = await fetch('http://localhost:3185/v1/events?pid=mlk_prod_pk_00000000000000000000000000000test&sdk=browser/0.2.1', {
      method: 'POST', mode: 'cors', credentials: 'omit', headers: { 'Content-Type': 'text/plain;charset=UTF-8' },
      body: JSON.stringify({ events: [{ schema_version: 1, event_id: crypto.randomUUID(), name: 'cors', occurred_at: new Date().toISOString() }] }),
    });
    return { type: response.type, status: response.status, retryAfter: response.headers.get('Retry-After'), requestId: response.headers.get('X-Request-Id') };
  });
  expect(readable).toEqual({ type: 'cors', status: scenario.status, retryAfter: scenario.retryAfter, requestId: '01900000-0000-7000-8000-000000000001' });
  expect((await state(request)).filter(record => record.method === 'OPTIONS')).toHaveLength(0);
});
test('queue honors exposed Retry-After then accepts its byte-identical retry', async ({ page, request }) => {
  await mode(request, 'rate'); await open(page);
  await page.evaluate(() => { window.tracker.track('retry_after'); void window.tracker.flush(); });
  await expect.poll(async () => (await posts(request)).length).toBe(1);
  await page.waitForTimeout(300); expect(await posts(request)).toHaveLength(1);
  await request.post('http://localhost:3185/control', { data: { mode: 'recover' } });
  await expect.poll(async () => page.evaluate(() => window.notices.some(notice => notice.status === 'accepted')), { timeout: 5000 }).toBe(true);
  const records = await posts(request); expect(records).toHaveLength(2); expect(records[1]?.raw).toBe(records[0]?.raw);
  expect((await state(request)).filter(record => record.method === 'OPTIONS')).toHaveLength(0);
});

for (const scenario of [
  { query: '', contentType: 'text/plain', status: 401, code: 'unauthorized' },
  { query: '?pid=mlk_prod_pk_00000000000000000000000000000test&pid=second', contentType: 'text/plain', status: 400, code: 'invalid_payload' },
  { query: '?pid=mlk_prod_pk_00000000000000000000000000000test&dt=one&dt=two', contentType: 'text/plain', status: 400, code: 'diagnostic_token_invalid' },
  { query: '?pid=mlk_prod_pk_00000000000000000000000000000test', contentType: 'application/json', status: 415, code: 'unsupported_media_type' },
  { query: '?pid=mlk_prod_sk_mock', contentType: 'application/xml', status: 403, code: 'wrong_key_type' },
]) test(`mock transport matrix ${scenario.status}/${scenario.code}/${scenario.query}`, async ({ request }) => {
  const response = await request.post(`http://localhost:3185/v1/events${scenario.query}`, {
    headers: { 'Content-Type': scenario.contentType }, data: '{}',
  });
  expect(response.status()).toBe(scenario.status); expect((await response.json()).code).toBe(scenario.code);
});
test('server contract accepts diagnostic dt on browser fetch and sendBeacon', async ({ page, request }) => {
  await mode(request, 'diagnostic_accept'); await open(page);
  await page.evaluate(async () => {
    const endpoint = 'http://localhost:3185/v1/events?pid=mlk_prod_pk_00000000000000000000000000000test&dt=mlk_prod_dt_00000000000000000000000000000test';
    const payload = () => JSON.stringify({ schema_version: 1, event_id: crypto.randomUUID(), name: 'diagnostic', occurred_at: new Date().toISOString() });
    const response = await fetch(endpoint, { method: 'POST', credentials: 'omit', headers: { 'Content-Type': 'text/plain' }, body: payload() });
    if (response.status !== 202) throw new Error('Diagnostic fetch rejected');
    if (!navigator.sendBeacon(endpoint, new Blob([payload()], { type: 'text/plain;charset=UTF-8' }))) throw new Error('Beacon not queued');
  });
  await expect.poll(async () => (await posts(request)).length).toBe(2);
  for (const record of await posts(request)) { expect(record.query.dt).toBe('mlk_prod_dt_00000000000000000000000000000test'); expect(record.body).not.toHaveProperty('events'); }
});

test('a sandboxed frame beacon on pagehide also carries Origin:null', async ({ page, request }) => {
  await open(page); await page.evaluate(() => { window.tracker.destroy(); const frame = document.createElement('iframe'); frame.id = 'opaque'; frame.sandbox.add('allow-scripts'); frame.src = '/opaque'; document.body.append(frame); });
  const frame = page.frames().find(frame => frame.url().endsWith('/opaque')) ?? await new Promise<import('@playwright/test').Frame>(resolve => page.once('framenavigated', resolve));
  await frame.waitForFunction(() => window.ready);
  const id = await frame.evaluate(() => window.tracker.track('opaque_leaving'));
  await page.evaluate(() => { document.getElementById('opaque')?.remove(); });
  await expect.poll(async () => (await posts(request)).length).toBe(1);
  const record = (await posts(request))[0]; expect(record?.origin).toBe('null'); expect(record?.body.events[0]?.event_id).toBe(id);
});
test('a 410 in one tab stops that tab only; the other keeps sending', async ({ page, context, request }) => {
  const second = await context.newPage(); await open(page); await open(second);
  await mode(request, 'gone');
  await page.evaluate(async () => { window.tracker.track('gone'); await window.tracker.flush(); });
  await expect.poll(async () => page.evaluate(() => window.notices.some(notice => notice.status === 'stopped'))).toBe(true);
  await mode(request, 'accept');
  const id = await second.evaluate(async () => { const id = window.tracker.track('still_here'); await window.tracker.flush(); return id; });
  await expect.poll(async () => (await posts(request)).flatMap(record => record.body.events).map(event => event.event_id)).toEqual([id]);
  expect(await page.evaluate(() => window.tracker.track('after_stop'))).toBeUndefined();
});
test('the published script starts from its tag in a real page, once per page', async ({ page, request }) => {
  await open(page); await page.evaluate(() => { window.tracker.destroy(); });
  const insert = (): Promise<void> => page.evaluate(() => new Promise<void>((resolve, reject) => {
    const script = document.createElement('script'); script.src = '/js/v0.2.1/script.js';
    script.dataset.project = 'mlk_prod_pk_00000000000000000000000000000test'; script.dataset.endpoint = 'http://localhost:3185/v1/events';
    script.onload = () => resolve(); script.onerror = () => reject(new Error('script did not load')); document.head.append(script);
  }));
  type Published = { metrilark?: Tracker; firstCopy?: Tracker };
  await insert();
  expect(await page.evaluate(() => typeof (window as unknown as Published).metrilark?.track)).toBe('function');
  await page.evaluate(() => { const published = window as unknown as Published; published.firstCopy = published.metrilark; });
  await insert();
  expect(await page.evaluate(() => { const published = window as unknown as Published; return published.metrilark === published.firstCopy; })).toBe(true);
  // Past the 1 s flush delay: a second tracker's pageview would have gone out by now.
  await page.waitForTimeout(1_500);
  await page.evaluate(async () => { await (window as unknown as Published).metrilark?.flush(); });
  await expect.poll(async () => (await posts(request)).flatMap(record => record.body.events).map(event => event.name)).toEqual(['pageview']);
  expect((await posts(request)).flatMap(record => record.body.events)).toHaveLength(1);
});
test('ten minutes offline spend no attempt; back online the same event goes out once', async ({ page, context, request }) => {
  await page.clock.install(); await open(page);
  await context.setOffline(true);
  const id = await page.evaluate(async () => { const id = window.tracker.track('long_offline'); await window.tracker.flush(); return id; });
  await page.clock.runFor(10 * 60_000);
  expect(await posts(request)).toHaveLength(0);
  expect(await page.evaluate(() => window.notices.filter(notice => notice.status === 'dropped'))).toEqual([]);
  await context.setOffline(false); await page.clock.runFor(5_000);
  await expect.poll(async () => (await posts(request)).flatMap(record => record.body.events).map(event => event.event_id)).toEqual([id]);
});
test('offline past the 15-minute budget drops the event and sends nothing later', async ({ page, context, request }) => {
  await page.clock.install(); await open(page);
  await context.setOffline(true);
  const id = await page.evaluate(() => window.tracker.track('lost_offline'));
  await page.clock.runFor(16 * 60_000);
  expect(await page.evaluate(() => window.notices.filter(notice => notice.status === 'dropped'))).toEqual([{ event_id: id, status: 'dropped', code: 'retry_exhausted' }]);
  await context.setOffline(false); await page.clock.runFor(60_000);
  expect(await posts(request)).toHaveLength(0);
});
