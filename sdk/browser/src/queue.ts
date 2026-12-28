import { afterCommit, commit, invokeExternal, notifyExternal } from './external';
import { byteLength, isRetryable, LIMITS, retryDelay } from './limits';
import { dayKey, PageTime } from './page-time';
import { parseResults } from './results';
import type { ClientEvent, Notice } from './types';
export const VERSION = '0.2.0';
export type EventBudget = Readonly<{ wall: number; monotonic: number }>;
type Entry = Readonly<{ event: ClientEvent; json: string; diagnostic?: string; reportDay?: string; wall: number; monotonic: number; attempts: number; readyMono: number; batch?: number }>;
type QueueOptions = Readonly<{ project: string; endpoint: string; debug?: boolean; onResult?: (notice: Notice) => void; onTerminal?: (code: string) => void }>;
type PagehideBudget = Readonly<{ bytes: number; events: number }>;
// `false` is reliable, `true` is not: only a browser that knows it is offline skips a send.
const isOffline = (): boolean => invokeExternal(() => typeof navigator !== 'undefined' && navigator.onLine === false) === true;
const age = (entry: Entry): number => Math.max(Date.now() - entry.wall, performance.now() - entry.monotonic);
// A time-on-page report next to events of a new day would link the two days (ADR-0011).
const isStaleReport = (entry: Entry): boolean => entry.reportDay !== undefined && entry.reportDay !== dayKey();
const isExhausted = (entry: Entry): boolean => age(entry) >= LIMITS.budgetMs || entry.attempts >= LIMITS.attempts;
const isAbout = (report: Entry, pageview: Entry): boolean => report.event.pageview_id === pageview.event.event_id;
/** Entries past their budget, their batches, and reports about a pageview lost with them. */
const lost = (entries: readonly Entry[]): readonly Entry[] => {
  const exhausted = entries.filter(isExhausted);
  return entries.filter(entry => exhausted.some(other => other === entry || entry.batch !== undefined && other.batch === entry.batch || isAbout(entry, other)));
};
const isReport = (entry: Entry): boolean => entry.reportDay !== undefined;
// Error codes the SDK acts on or passes to onResult; anything else stays request_rejected.
const REJECTION_CODES: readonly string[] = ['invalid_payload', 'invalid_occurred_at', 'event_too_old', 'hostname_not_allowed', 'event_name_blocked', 'diagnostic_token_invalid'];
const RESPONSE_CODES: readonly string[] = ['quota_exceeded', 'rate_limited', ...REJECTION_CODES];
type ErrorInfo = Readonly<{ code?: string; scope?: string }>;
type ResponseResult = Readonly<{ response: Response; body: unknown; code: string | undefined; scope?: string | undefined }>;
// Only known codes and the scope of a 429 leave the response: nothing else is kept.
const errorInfo = async (response: Response): Promise<ErrorInfo> => {
  try {
    const body: unknown = await invokeExternal(() => response.json());
    if (typeof body !== 'object' || body === null) return {};
    const code = 'code' in body && typeof body.code === 'string' && RESPONSE_CODES.includes(body.code) ? body.code : undefined;
    const scope = 'scope' in body && body.scope === 'ip_prefix' ? body.scope : undefined;
    return { ...(code ? { code } : {}), ...(scope ? { scope } : {}) };
  } catch { return {}; }
};
export class EventQueue {
  private entries: readonly Entry[] = [];
  private active: readonly Entry[] = [];
  private timer: ReturnType<typeof setTimeout> | undefined;
  private scheduled = false;
  private timerVersion = 0;
  private controller: AbortController | undefined;
  private generation = 0;
  private batchSequence = 0;
  private stopped = false;
  private hidden = false;
  // Monotonic time before which nothing is sent: a retryable failure pauses the
  // whole queue, not only its own batch (ADR-0002 §11, max(Retry-After, backoff)).
  private pausedUntilMono = 0;
  private timerDueMono = 0;
  // After `online`, new events do not cut the reconnect jitter short.
  private jitterUntilMono = 0;
  readonly pageTime = new PageTime((report, day) => this.enqueue(report, undefined, undefined, day));
  constructor(private readonly options: QueueOptions) {}
  /** Work started in `generation` may still change state: nothing stopped, hid or replaced it since. */
  private isCurrent(generation: number): boolean {
    return generation === this.generation && !this.stopped && !this.hidden;
  }
  enqueue(event: ClientEvent, diagnostic?: string, budget?: EventBudget, reportDay?: string): boolean {
    if (this.stopped || this.hidden) return false;
    const generation = this.generation;
    const json = JSON.stringify(event);
    const bytes = byteLength(json);
    const snapshot = JSON.parse(json) as ClientEvent;
    const wall = budget?.wall ?? Date.now(); const monotonic = budget?.monotonic ?? performance.now(); const readyMono = performance.now();
    if (!this.isCurrent(generation)) return false;
    if (bytes > LIMITS.eventBytes) { this.notice({ event, reportDay }, { status: 'dropped', code: 'payload_too_large' }); return false; }
    // Reports are counted apart: they never take a place from the site's events.
    if ([...this.entries, ...this.active].filter(entry => isReport(entry) === (reportDay !== undefined)).length >= LIMITS.queueEvents) { this.notice({ event, reportDay }, { status: 'dropped', code: 'queue_full' }); return false; }
    this.entries = [...this.entries, { event: snapshot, json, ...(diagnostic ? { diagnostic } : {}), ...(reportDay ? { reportDay } : {}), wall, monotonic, attempts: 0, readyMono }];
    // An earlier timer may wait for a diagnostic retry; a new ordinary event goes out
    // after the usual flush delay, or when the queue pause ends.
    const wanted = Math.max(LIMITS.flushMs, this.pausedUntilMono - performance.now(), this.jitterUntilMono - performance.now());
    if (this.scheduled && this.timerDueMono > performance.now() + wanted) this.cancelTimer();
    this.schedule(wanted);
    return true;
  }
  /** Tells the site about its event. Reports are the tracker's own messages: `onResult` never sees them. */
  private notice(entry: Readonly<{ event: ClientEvent; reportDay?: string | undefined }> | undefined, notice: Notice): void {
    if (!entry || entry.reportDay !== undefined) return;
    const { event_id } = entry.event;
    // A pageview that never reached the server gets no reports; one in a beacon may have reached it.
    if (notice.status === 'rejected' || notice.status === 'dropped' && notice.code !== 'beacon_unconfirmed') {
      this.pageTime.end(event_id);
      this.entries = this.entries.filter(other => other.event.pageview_id !== event_id);
    }
    notifyExternal(this.options.onResult ? () => this.options.onResult?.({ event_id, ...notice }) : undefined);
  }
  private cancelTimer(): void {
    const timer = this.timer;
    this.timer = undefined; this.scheduled = false; this.timerVersion += 1;
    if (timer !== undefined) afterCommit(() => { invokeExternal(() => clearTimeout(timer)); });
  }
  private schedule(delay: number): void {
    if (this.scheduled || this.stopped || this.hidden || this.active.length) return;
    this.scheduled = true;
    this.timerDueMono = performance.now() + Math.max(0, delay);
    const version = ++this.timerVersion;
    afterCommit(() => {
      if (version !== this.timerVersion || !this.scheduled) return;
      const timer = invokeExternal(() => setTimeout(() => {
        if (version !== this.timerVersion || !this.scheduled) return;
        this.timer = undefined; this.scheduled = false;
        void invokeExternal(() => this.flush());
      }, Math.max(0, delay)));
      if (version === this.timerVersion && this.scheduled) this.timer = timer;
      else if (timer !== undefined) invokeExternal(() => clearTimeout(timer));
    });
  }
  private url(diagnostic?: string): string {
    const endpoint = new URL(this.options.endpoint);
    endpoint.searchParams.set('pid', this.options.project);
    endpoint.searchParams.set('sdk', `browser/${VERSION}`);
    if (diagnostic) endpoint.searchParams.set('dt', diagnostic);
    return endpoint.href;
  }
  private dropStaleReports(): void {
    // The other events of a retried batch keep their own bytes and ids.
    this.entries = this.entries.filter(entry => !isStaleReport(entry));
  }
  private expire(): void {
    this.dropStaleReports();
    const expired = lost(this.entries);
    this.entries = this.entries.filter(entry => !expired.includes(entry));
    expired.forEach(entry => this.notice(entry, { status: 'dropped', code: 'retry_exhausted' }));
  }
  async flush(): Promise<void> {
    if (this.stopped || this.hidden || this.active.length) return;
    this.cancelTimer();
    const beforeExpire = this.generation;
    commit(() => this.expire());
    // Expiration callbacks may flush, hide or destroy the tracker synchronously.
    if (this.generation !== beforeExpire || this.stopped || this.hidden || this.active.length) return;
    // Offline (council 2-04, round 2): no attempt is spent; the budget still bounds the wait.
    if (isOffline()) { this.scheduleOffline(); return; }
    if (performance.now() < this.pausedUntilMono) { this.scheduleNext(); return; }
    const ready = this.entries.filter(entry => entry.readyMono <= performance.now());
    const first = ready[0];
    // Retrying the original group preserves the complete request bytes, even after new arrivals.
    const candidates = first?.batch === undefined ? ready.filter(entry => entry.batch === undefined) : this.entries.filter(entry => entry.batch === first.batch);
    const batch = this.select(candidates, LIMITS.bodyBytes);
    if (!batch.length) { this.scheduleNext(); return; }
    this.entries = this.entries.filter(entry => !batch.includes(entry));
    const batchId = batch[0]?.batch ?? ++this.batchSequence;
    this.active = batch.map(entry => ({ ...entry, batch: batchId, attempts: entry.attempts + 1 }));
    const active = this.active;
    const generation = ++this.generation;
    const ownsRequest = (): boolean => this.isCurrent(generation);
    this.controller = new AbortController();
    const controller = this.controller;
    const remaining = Math.min(...active.map(entry => LIMITS.budgetMs - age(entry)));
    const deadlineAt = performance.now() + Math.min(remaining, LIMITS.requestTimeoutMs);
    let timeout: ReturnType<typeof setTimeout> | undefined;
    const deadline = new Promise<never>((_, reject) => {
      timeout = invokeExternal(() => setTimeout(() => { reject(new Error('request_timeout')); }, Math.min(remaining, LIMITS.requestTimeoutMs)));
    });
    try {
      if (!ownsRequest()) return;
      const response = await Promise.race([this.request(active, controller.signal), deadline]);
      if (timeout !== undefined) invokeExternal(() => clearTimeout(timeout));
      if (!ownsRequest()) return;
      // Body timeout is independent: it cannot turn terminal headers into a network retry.
      const result = await this.readResponse(response, active, deadlineAt, ownsRequest);
      if (ownsRequest()) this.handle(active, result, controller);
    } catch {
      if (ownsRequest()) commit(() => {
        const delay = this.retryDelay(active, null);
        if (!ownsRequest()) return;
        this.detach(); this.retry(active, delay); this.scheduleNext();
        afterCommit(() => { invokeExternal(() => controller.abort()); });
      });
    } finally {
      if (timeout !== undefined) invokeExternal(() => clearTimeout(timeout));
      if (ownsRequest()) {
        this.active = []; this.controller = undefined;
        this.scheduleNext();
      }
    }
  }
  private body(entries: readonly Entry[]): string {
    return entries[0]?.diagnostic ? entries[0].json : `{"events":[${entries.map(entry => entry.json).join(',')}]}`;
  }
  private select(entries: readonly Entry[], maxBytes: number, maxEvents: number = LIMITS.batchEvents): readonly Entry[] {
    if (maxEvents <= 0) return [];
    const first = entries[0];
    // A diagnostic token is valid for one raw event, never a package (OpenAPI).
    if (first?.diagnostic) return byteLength(first.json) <= maxBytes ? [first] : [];
    let selected: readonly Entry[] = [];
    for (const entry of entries.filter(entry => !entry.diagnostic)) {
      const candidate = [...selected, entry];
      if (candidate.length > maxEvents || byteLength(this.body(candidate)) > maxBytes) break;
      selected = candidate;
    }
    return selected;
  }
  private async request(entries: readonly Entry[], signal: AbortSignal): Promise<Response> {
    const pending = invokeExternal(() => fetch(this.url(entries[0]?.diagnostic), { method: 'POST', credentials: 'omit', mode: 'cors', redirect: 'error', referrerPolicy: 'no-referrer', headers: { 'Content-Type': 'text/plain;charset=UTF-8' }, body: this.body(entries), signal }));
    if (!pending) throw new Error('request_failed');
    return pending;
  }
  private async readResponse(response: Response, entries: readonly Entry[], deadlineAt: number, ownsRequest: () => boolean): Promise<ResponseResult> {
    if (response.status !== 202 && response.status !== 400 && !isRetryable(response.status)) {
      return { response, body: undefined, code: undefined };
    }
    let timeout: ReturnType<typeof setTimeout> | undefined;
    const remaining = Math.min(...entries.map(entry => LIMITS.budgetMs - age(entry)));
    const deadline = new Promise<undefined>(resolve => {
      timeout = invokeExternal(() => setTimeout(() => { resolve(undefined); }, Math.max(0, Math.min(remaining, deadlineAt - performance.now()))));
    });
    try {
      if (!ownsRequest()) return { response, body: undefined, code: undefined };
      const value: unknown = await Promise.race([response.status === 202 ? Promise.resolve(invokeExternal(() => response.json())).catch(() => undefined) : errorInfo(response), deadline]);
      const info: ErrorInfo = response.status !== 202 && typeof value === 'object' && value !== null ? value : {};
      return { response, body: response.status === 202 ? value : undefined, code: info.code, scope: info.scope };
    } finally { if (timeout !== undefined) invokeExternal(() => clearTimeout(timeout)); }
  }
  private detach(): void {
    this.active = []; this.controller = undefined; this.generation += 1;
  }
  private handle(entries: readonly Entry[], result: ResponseResult, controller: AbortController): void {
    const { response, body, code, scope } = result;
    commit(() => {
      if (response.status === 410 || response.status === 429 && code === 'quota_exceeded') {
        const reason = response.status === 410 ? 'project_unavailable' : 'quota_exceeded';
        // Internal coordinator commits the project flag and every sibling first.
        if (this.options.onTerminal) this.options.onTerminal(reason);
        this.stop(reason);
      } else {
        const generation = this.generation;
        const retryAfter = isRetryable(response.status) ? invokeExternal(() => response.headers.get('Retry-After')) ?? null : null;
        const results = response.status === 202 ? parseResults(body, entries.map(entry => entry.event)) : undefined;
        const delay = response.status === 202 && !results || isRetryable(response.status) ? this.retryDelay(entries, retryAfter) : 0;
        if (!this.isCurrent(generation)) return;
        this.detach();
        if (response.status === 202) {
          if (results) results.forEach(result => this.notice(entries[result.index], result));
          else this.retry(entries, delay);
        // The token's own limit (429 with scope ip_prefix, failed lookups) holds back only
        // that diagnostic request; every other retryable answer pauses the queue.
        } else if (isRetryable(response.status)) this.retry(entries, delay, !(entries[0]?.diagnostic && response.status === 429 && scope === 'ip_prefix'));
        else entries.forEach(entry => this.notice(entry, { status: 'dropped', code: response.status === 400 && code !== undefined && REJECTION_CODES.includes(code) ? code : response.status >= 500 ? 'server_error' : 'request_rejected' }));
        this.scheduleNext();
        afterCommit(() => { invokeExternal(() => controller.abort()); });
      }
      if (this.options.debug) afterCommit(() => {
        const requestId = invokeExternal(() => response.headers.get('X-Request-Id'));
        // Debug mode only: the site owner asked to see request ids in the console.
        // eslint-disable-next-line no-console
        if (requestId && /^[a-f0-9-]{36}$/i.test(requestId)) invokeExternal(() => console.warn(`Metrilark request ${requestId}`));
      });
    });
  }
  private retryDelay(entries: readonly Entry[], retryAfter: string | null): number {
    const random = invokeExternal(() => Math.random());
    return retryDelay(entries[0]?.attempts ?? 1, retryAfter, typeof random === 'number' && Number.isFinite(random) ? random : 0);
  }
  private retry(entries: readonly Entry[], delay: number, pausesQueue = true): void {
    if (pausesQueue) this.pausedUntilMono = Math.max(this.pausedUntilMono, performance.now() + delay);
    if (entries.some(entry => entry.attempts >= LIMITS.attempts || age(entry) + delay >= LIMITS.budgetMs)) {
      entries.forEach(entry => this.notice(entry, { status: 'dropped', code: 'retry_exhausted' }));
      return;
    }
    const readyMono = performance.now() + delay;
    this.entries = [...this.entries, ...entries.map(entry => ({ ...entry, readyMono }))];
  }
  private scheduleNext(): void {
    const now = performance.now();
    if (this.entries.length) this.schedule(Math.min(...this.entries.map(entry => Math.min(Math.max(entry.readyMono, this.pausedUntilMono) - now, LIMITS.budgetMs - age(entry)))));
  }
  private scheduleOffline(): void {
    if (this.entries.length) this.schedule(Math.min(LIMITS.offlineRecheckMs, ...this.entries.map(entry => LIMITS.budgetMs - age(entry))));
  }
  /** The browser is back online: send after a jittered wait, so pages do not all send at once. */
  online(): void {
    commit(() => {
      if (this.stopped || this.hidden || this.active.length || !this.entries.length) return;
      this.cancelTimer();
      const attempt = Math.max(...this.entries.map(entry => entry.attempts)) + 1;
      const random = invokeExternal(() => Math.random());
      const jitter = retryDelay(attempt, null, typeof random === 'number' && Number.isFinite(random) ? random : 0);
      this.jitterUntilMono = performance.now() + jitter;
      this.schedule(Math.max(this.pausedUntilMono - performance.now(), jitter));
    });
  }
  /** Whether pagehide has an event of the site to deliver, not only reports. */
  hasBeaconEvents(): boolean { return [...this.active, ...this.entries].some(entry => !entry.diagnostic && !isReport(entry) && !isExhausted(entry)); }
  pagehide(budget: PagehideBudget = { bytes: LIMITS.beaconBytes, events: LIMITS.batchEvents }): PagehideBudget {
    return commit(() => {
      if (this.hidden || this.stopped) return { bytes: 0, events: 0 };
      this.hidden = true;
      this.generation += 1;
      this.cancelTimer();
      this.entries = [...this.active, ...this.entries]; this.active = [];
      this.dropStaleReports();
      const controller = this.controller;
      // Reports go last: the budget cuts the tail, never the site's events.
      const pending = [...this.entries.filter(entry => !isReport(entry)), ...this.entries.filter(isReport)];
      const exhausted = pending.filter(isExhausted);
      const available = pending.filter(entry => !exhausted.some(other => other === entry || isAbout(entry, other)));
      const selected = this.select(available.filter(entry => !entry.diagnostic), budget.bytes, budget.events);
      const bytes = selected.length ? byteLength(this.body(selected)) : 0;
      this.entries = []; this.controller = undefined;
      if (controller) afterCommit(() => { invokeExternal(() => controller.abort()); });
      const overflow = available.filter(entry => !selected.includes(entry));
      const expired = pending.filter(entry => !available.includes(entry));
      afterCommit(() => {
        if (selected.length) {
          const isQueued = invokeExternal(() => navigator.sendBeacon(this.url(), new Blob([this.body(selected)], { type: 'text/plain;charset=UTF-8' }))) === true;
          selected.forEach(entry => this.notice(entry, { status: 'dropped', code: isQueued ? 'beacon_unconfirmed' : 'beacon_failed' }));
        }
        overflow.forEach(entry => this.notice(entry, { status: 'dropped', code: entry.diagnostic ? 'diagnostic_discarded' : 'pagehide_limit' }));
        expired.forEach(entry => this.notice(entry, { status: 'dropped', code: 'retry_exhausted' }));
      });
      return { bytes, events: selected.length };
    });
  }
  pageshow(): void { if (!this.stopped) this.hidden = false; }
  stop(code = 'destroyed'): void {
    commit(() => {
      if (this.stopped) return;
      this.stopped = true;
      this.generation += 1;
      this.cancelTimer();
      const controller = this.controller;
      const pending = [...this.active, ...this.entries];
      this.entries = []; this.active = []; this.controller = undefined;
      if (controller) afterCommit(() => { invokeExternal(() => controller.abort()); });
      pending.forEach(entry => this.notice(entry, { status: 'stopped', code }));
    });
  }
}
