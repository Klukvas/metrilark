import { afterEach, describe, expect, it, vi } from 'vitest';
import { execFileSync } from 'node:child_process';
import { EventQueue } from '../src/queue';
import { parseResults } from '../src/results';
import type { ClientEvent, Notice, Result } from '../src/types';
type Scenario = { case: string; project_id: string; input: { source_class: string; body: ClientEvent | { events: ClientEvent[] } }; actual: { results: Result[]; http_status: number; error_code?: string }; expected: unknown };
const scenarios: Scenario[] = JSON.parse(execFileSync('python3', ['-B', 'test/reference.py'], { encoding: 'utf8', maxBuffer: 32 * 1024 * 1024 }));
afterEach(() => { vi.unstubAllGlobals(); vi.useRealTimers(); });
describe('independent reference mock against all golden expected.ingest', () => {
  it('includes nested additional projects with independent project contexts', () => {
    expect(scenarios).toHaveLength(508);
    const first = scenarios.filter(scenario => scenario.case.endsWith('#3701'));
    const second = scenarios.filter(scenario => scenario.case.endsWith('#3702'));
    expect(first).toHaveLength(9); expect(second).toHaveLength(5);
    expect(new Set([...first, ...second].map(scenario => scenario.project_id)).size).toBe(2);
  });
  it.each(scenarios.map((scenario, index) => ({ ...scenario, title: `${scenario.case} request ${index + 1}` })))('$title', async scenario => {
    // The response is computed from input and reference state, never copied from expected.
    expect(scenario.actual).toEqual(scenario.expected);
    const events = 'events' in scenario.input.body ? scenario.input.body.events : [scenario.input.body];
    // Ordinary browser runtime emits batches; golden single 400/409 are adapted to actual wire Errors
    // separately below. General IngestResult parser consumes all source fields for forward compatibility.
    expect(parseResults({ results: scenario.actual.results }, events)).toEqual(scenario.actual.results);
    if (scenario.input.source_class !== 'public_browser') return;
    const notices: Notice[] = [];
    vi.stubGlobal('fetch', vi.fn(async (_url, init) => {
      expect(JSON.parse(String(init?.body)).events).toEqual(JSON.parse(JSON.stringify(events)));
      return Response.json({ results: scenario.actual.results }, { status: 202 });
    }));
    const queue = new EventQueue({ project: 'mlk_prod_pk_00000000000000000000000000000test', endpoint: 'https://ingest.example/v1/events', onResult: notice => notices.push(notice) });
    events.forEach(event => queue.enqueue(event)); await queue.flush(); queue.stop();
    expect(notices).toEqual(scenario.actual.results);
  });
  it('handles actual single Error409 wire without retry and without leaking server message', async () => {
    const notices: Notice[] = [];
    const fetch = vi.fn(async () => Response.json({ code: 'event_conflict', message: 'secret canary', request_id: 'test' }, { status: 409 })); vi.stubGlobal('fetch', fetch);
    const scenario = scenarios.find(scenario => scenario.actual.http_status === 409 && scenario.input.source_class === 'public_browser'); if (!scenario) throw new Error('Missing conflict fixture');
    const queue = new EventQueue({ project: 'mlk_prod_pk_00000000000000000000000000000test', endpoint: 'https://ingest.example/v1/events', onResult: notice => notices.push(notice) });
    queue.enqueue(scenario.input.body as ClientEvent); await queue.flush(); queue.stop();
    expect(fetch).toHaveBeenCalledTimes(1); expect(notices).toMatchObject([{ status: 'dropped', code: 'request_rejected' }]); expect(JSON.stringify(notices)).not.toContain('canary');
  });
  it('uses index when invalid event_id is unreadable and forwards all safe detail fields', async () => {
    const source = scenarios[0]; if (!source) throw new Error('No fixtures'); const item = source.input.body as ClientEvent;
    const result = { index: 0, status: 'rejected', code: 'invalid_payload', details: { fields: [{ path: '/business_key', code: 'browser_source' }, { path: '/properties/plan', code: 'invalid_format' }] } } as const;
    vi.stubGlobal('fetch', vi.fn(async () => Response.json({ results: [result] }, { status: 202 })));
    const notices: Notice[] = []; const queue = new EventQueue({ project: 'mlk_prod_pk_00000000000000000000000000000test', endpoint: 'https://ingest.example/v1/events', onResult: notice => notices.push(notice) });
    queue.enqueue(item); await queue.flush(); queue.stop(); expect(notices).toEqual([{ ...result, event_id: item.event_id }]);
  });
});
