import { validBackendKey } from "./ids.js";
import { inspect } from "node:util";
import { addAbortListener } from "node:events";
import { performance } from "node:perf_hooks";
import { LIMITS, SDK_VERSION, backoffMs, retryAfter, isRetryable, trimOws } from "./limits.js";
import { splitIntoBatches } from "./batching.js";
import { onAbort, stopFrom, stopReached, timeLeft, type FlushOptions, type Stop } from "./stop.js";
import { prepareForWire } from "./privacy.js";
import { endpoint, prepareEvent, prepareInput, normalizeDiagnosticToken } from "./validation.js";
import { createTransport } from "./transport.js";
import { errorCode, parseIngestResult, responseJson } from "./response.js";
import type {
  BatchOutcome,
  Clock,
  DeliveryReport,
  Event,
  EventInput,
  IngestResult,
  Notice,
  Resolver,
  Transport,
  WireResponse,
  DiscardReason,
} from "./types.js";

const stoppedKeys = new Set<string>();
const DEFAULT_MAX_QUEUE_EVENTS = 1_000;
const DEFAULT_MAX_QUEUE_BYTES = 5 * 1_024 * 1_024;
const defaultClock: Clock = {
  wall: Date.now,
  monotonic: () => performance.now(),
  // Retry waits never keep the process alive: shutdown is the application's
  // call, bounded with flush({ timeoutMs }) or an AbortSignal.
  sleep: (ms) => new Promise((resolve) => setTimeout(resolve, ms).unref()),
};
/** A reply reduced to what delivery decides on; status is undefined after a network failure. */
type Reply = Readonly<{
  status: number | undefined;
  retryAfter: string | undefined;
  parsed: IngestResult | undefined;
  code: string | undefined;
}>;
/** What one batch ended with: final outcomes and the events left for a later flush. */
type Delivered = Readonly<{ outcomes: readonly BatchOutcome[]; leftover: readonly Queued[] }>;
const NO_REPLY: Reply = {
  status: undefined,
  retryAfter: undefined,
  parsed: undefined,
  code: undefined,
};
type Queued = Readonly<{
  event: Event;
  bytes: number;
  wall: number;
  mono: number;
  droppedParameters: number;
  omittedUrl: boolean;
}>;
export type ClientOptions = Readonly<{
  backendKey: string;
  endpoint: string;
  diagnosticToken?: string;
  retryBudgetMs?: number;
  requestTimeoutMs?: number;
  maxQueueEvents?: number;
  maxQueueBytes?: number;
  onNotice?: (notice: Notice) => void;
  /** Deterministic testing and private-network deployments; DNS addresses affect TCP only. */
  resolver?: Resolver;
  transport?: Transport;
  clock?: Clock;
  random?: () => number;
  randomBytes?: (size: number) => Uint8Array;
}>;

export class Metrilark {
  #key: string;
  #url: URL;
  #diagnostic: string | undefined;
  #diagnosticSecret: string | undefined;
  #budget: number;
  #timeout: number;
  #maxQueueEvents: number;
  #maxQueueBytes: number;
  #retained = new Set<Queued>();
  #retainedBytes = 0;
  #clock: Clock;
  #transport: Transport;
  #random: () => number;
  #entropy: ((size: number) => Uint8Array) | undefined;
  #notice: ((notice: Notice) => void) | undefined;
  // Appended in place: copying on every track() made a long queue quadratic.
  #queue: Queued[] = [];
  #tail: Promise<unknown> = Promise.resolve();
  #flushSequence = 0;
  #interruptedThrough = 0;
  #activeFlush: Readonly<{ sequence: number; controller: AbortController }> | undefined;
  constructor(options: ClientOptions) {
    try {
      if (!validBackendKey(options.backendKey)) throw new Error("Invalid backend key format");
      this.#key = options.backendKey;
      this.#url = endpoint(options.endpoint);
      this.#budget = options.retryBudgetMs ?? LIMITS.defaultRetryMs;
      this.#timeout = options.requestTimeoutMs ?? LIMITS.requestTimeoutMs;
      this.#maxQueueEvents = options.maxQueueEvents ?? DEFAULT_MAX_QUEUE_EVENTS;
      this.#maxQueueBytes = options.maxQueueBytes ?? DEFAULT_MAX_QUEUE_BYTES;
      if (
        !Number.isSafeInteger(this.#maxQueueEvents) ||
        this.#maxQueueEvents <= 0 ||
        !Number.isSafeInteger(this.#maxQueueBytes) ||
        this.#maxQueueBytes <= 0
      )
        throw new Error("Invalid queue limit");
      if (!Number.isFinite(this.#budget) || this.#budget <= 0 || this.#budget > LIMITS.maxRetryMs)
        throw new Error("Invalid retry budget; maximum is 72 hours");
      if (
        !Number.isFinite(this.#timeout) ||
        this.#timeout <= 0 ||
        this.#timeout > LIMITS.requestTimeoutMs
      )
        throw new Error("Invalid request timeout");
      this.#diagnostic = normalizeDiagnosticToken(options.diagnosticToken);
      this.#diagnosticSecret = this.#diagnostic;
      this.#clock = options.clock ?? defaultClock;
      this.#transport = options.transport ?? createTransport(options.resolver);
      this.#random = options.random ?? Math.random;
      this.#entropy = options.randomBytes;
      this.#notice = options.onNotice;
    } catch {
      throw new Error("Invalid SDK configuration");
    }
  }
  toString(): string {
    return "Metrilark([redacted])";
  }
  toJSON(): string {
    return this.toString();
  }
  [inspect.custom](): string {
    return this.toString();
  }
  get stopped(): boolean {
    return stoppedKeys.has(this.#key);
  }
  get pending(): number {
    return this.#queue.length;
  }
  track(input: EventInput): string {
    try {
      const entry = this.#prepare(input);
      this.#enqueue([entry]);
      return entry.event.event_id;
    } catch {
      throw new Error("Invalid event; check event fields and business_key format");
    }
  }
  #prepare(input: EventInput): Queued {
    let wall: number, mono: number, event: Event, droppedParameters: number, omittedUrl: boolean;
    try {
      wall = this.#clock.wall();
      mono = this.#clock.monotonic();
      // Stage one runs once here; the wire event is then checked against every limit.
      const prepared = prepareForWire(prepareInput(input, wall, this.#entropy));
      droppedParameters = prepared.droppedParameters;
      omittedUrl = prepared.omittedUrl;
      event = prepareEvent(prepared.event, wall);
      if (
        event.event_id.includes(this.#key) ||
        (this.#diagnosticSecret && event.event_id.toLowerCase().includes(this.#diagnosticSecret))
      )
        throw new Error("Invalid event id");
    } catch {
      throw new Error("Invalid event; check event fields and business_key format");
    }
    return {
      event,
      bytes: Buffer.byteLength(JSON.stringify(event)),
      wall,
      mono,
      droppedParameters,
      omittedUrl,
    };
  }
  /** Limits include entries captured by scheduled and running flushes. */
  #enqueue(entries: readonly Queued[]): Readonly<{ discarded: number; overflow: boolean }> {
    let overflow = 0;
    const admitted: Queued[] = [];
    for (const entry of entries) {
      if (this.stopped) continue;
      if (
        this.#retained.size >= this.#maxQueueEvents ||
        entry.bytes > this.#maxQueueBytes - this.#retainedBytes
      ) {
        overflow += 1;
        continue;
      }
      this.#retained.add(entry);
      this.#retainedBytes += entry.bytes;
      admitted.push(entry);
    }
    for (const { event, droppedParameters, omittedUrl } of entries) {
      if (droppedParameters)
        this.#emit({ type: "url_truncation", count: droppedParameters, reason: "query_parameter" });
      if (omittedUrl) this.#emit({ type: "url_truncation", count: 1, reason: "url" });
      const numericIdentifiers = Object.values(event.properties ?? {}).filter(
        (value) =>
          typeof value === "number" &&
          Number.isInteger(value) &&
          Math.abs(value) >= LIMITS.numericIdentifierWarningThreshold,
      ).length;
      if (numericIdentifiers)
        this.#emit({ type: "numeric_identifier_warning", count: numericIdentifiers });
    }
    // Reserve capacity before callbacks can reenter, but preserve the warning
    // seam: a callback's flush must not steal this send's events and report.
    const stopped = this.stopped;
    if (stopped) this.#release(admitted);
    const discarded = stopped ? entries.length : overflow;
    if (discarded)
      this.#emit({ type: "discard", count: discarded, reason: stopped ? "stopped" : "queue_full" });
    if (!stopped) for (const entry of admitted) this.#queue.push(entry);
    return { discarded, overflow: !stopped && overflow > 0 };
  }
  send(
    inputs: EventInput | readonly EventInput[],
    options: FlushOptions = {},
  ): Promise<DeliveryReport> {
    try {
      stopFrom(options, 0);
    } catch {
      return Promise.reject(new Error("Invalid flush options"));
    }
    try {
      const list: readonly EventInput[] = isEventList(inputs) ? inputs : [inputs];
      const { discarded, overflow } = this.#enqueue(
        Array.from(list, (input) => this.#prepare(input)),
      );
      // Rejected sends must not grow the flush chain behind blocked delivery,
      // whatever their options. With events already queued (by track() or a
      // requeue) a rejected send still delivers them; that flush takes the
      // whole queue, so the next rejected send finds it empty.
      if (overflow && discarded === list.length && !this.#queue.length)
        return Promise.resolve({ batches: [{ discarded }] });
      if (!discarded) return this.flush(options);
      return this.flush(options).then((report) => ({
        ...report,
        batches: [{ discarded }, ...report.batches],
      }));
    } catch {
      return Promise.reject(new Error("Invalid events"));
    }
  }
  /**
   * Sends the queue. With `timeoutMs` or `signal` it gives up at the deadline:
   * the request in flight is aborted, a retry wait ends, and undelivered
   * events go back to the front of the queue with a `flush_incomplete` notice.
   * Flushes run in order, so the deadline also ends flushes started before
   * this one: a shutdown flush is never stuck behind a long retry wait.
   */
  flush(options: FlushOptions = {}): Promise<DeliveryReport> {
    let own: Stop;
    try {
      own = stopFrom(options, this.#clock.monotonic());
    } catch {
      return Promise.reject(new Error("Invalid flush options"));
    }
    const sequence = ++this.#flushSequence;
    const release = this.#interruptAt(sequence, options);
    const queued = this.#queue.splice(0);
    const run = this.#tail
      .then(async () => {
        // Queued flushes remember cancellation as a prefix, without retaining
        // one linked controller per predecessor. Only delivery needs a signal.
        const controller = new AbortController();
        this.#activeFlush = { sequence, controller };
        if (sequence <= this.#interruptedThrough) controller.abort();
        try {
          return await this.#flush(queued, { deadline: own.deadline, signal: controller.signal });
        } finally {
          this.#activeFlush = undefined;
        }
      })
      .catch(() => {
        throw new Error("Delivery failed");
      })
      .finally(release);
    this.#tail = run.then(
      () => undefined,
      () => undefined,
    );
    return run;
  }
  /**
   * Interrupts this flush and every predecessor at its deadline or signal.
   * The deadline timer
   * keeps the process alive on purpose: it is finite, the application chose
   * it, and it wakes the unref'd retry waits of every flush it ends.
   */
  #interruptAt(sequence: number, options: FlushOptions): () => void {
    const interrupt = (): void => {
      this.#interruptedThrough = Math.max(this.#interruptedThrough, sequence);
      if (this.#activeFlush && this.#activeFlush.sequence <= this.#interruptedThrough)
        this.#activeFlush.controller.abort();
    };
    const timer =
      options.timeoutMs === undefined ? undefined : setTimeout(interrupt, options.timeoutMs);
    // An already-aborted shutdown must stop predecessors before their next microtask.
    if (options.signal?.aborted) interrupt();
    // Application listeners may stop ordinary abort-event propagation.
    const aborted =
      options.signal && !options.signal.aborted
        ? addAbortListener(options.signal, interrupt)
        : undefined;
    return () => {
      clearTimeout(timer);
      aborted?.[Symbol.dispose]();
    };
  }
  #emit(notice: Notice): void {
    try {
      void Promise.resolve(this.#notice?.(Object.freeze(notice))).catch(() => {
        /* Discard callback errors without inspecting their payload, stack, or cause. */
      });
    } catch {
      /* Application callback errors cannot leak credentials or interrupt delivery. */
    }
  }
  #remaining(entries: readonly Queued[]): number {
    return Math.min(
      ...entries.map(
        (entry) =>
          this.#budget -
          Math.max(0, this.#clock.wall() - entry.wall, this.#clock.monotonic() - entry.mono),
      ),
    );
  }
  #discard(entries: readonly Queued[], reason: DiscardReason): BatchOutcome {
    this.#emit({ type: "discard", count: entries.length, reason });
    return { discarded: entries.length };
  }
  #release(entries: readonly Queued[]): void {
    for (const entry of entries)
      if (this.#retained.delete(entry)) this.#retainedBytes -= entry.bytes;
  }
  async #flush(entries: readonly Queued[], stop: Stop): Promise<DeliveryReport> {
    const requeued = new Set<Queued>();
    try {
      const outcomes: BatchOutcome[] = [];
      const leftover: Queued[] = [];
      const live = this.#dropExpired(entries, 0, "retry_budget_exhausted", outcomes);
      for (const batch of splitIntoBatches(live, this.#diagnostic !== undefined)) {
        if (stopReached(stop, this.#clock.monotonic())) {
          leftover.push(...batch);
          continue;
        }
        // Earlier batches may consume time while this one waits; serialize only survivors.
        const fresh = this.#dropExpired(batch, 0, "retry_budget_exhausted", outcomes);
        if (!fresh.length) continue;
        const delivered = await this.#deliver(fresh, this.#diagnostic, stop);
        outcomes.push(...delivered.outcomes);
        leftover.push(...delivered.leftover);
      }
      if (!leftover.length) return { batches: outcomes };
      if (this.stopped) {
        outcomes.push(this.#discard(leftover, "stopped"));
        return { batches: outcomes };
      }
      // Undelivered events keep their ids and budgets for the next flush, in
      // creation order even when several interrupted flushes return events.
      this.#queue = [...leftover, ...this.#queue].sort((first, second) => first.mono - second.mono);
      for (const entry of leftover) requeued.add(entry);
      this.#emit({ type: "flush_incomplete", pending: leftover.length });
      return { batches: outcomes, requeued: leftover.length };
    } finally {
      // Completed batches remain referenced by this flush until it settles.
      // Keep their reservations too; requeued entries retain theirs unchanged.
      this.#release(entries.filter((entry) => !requeued.has(entry)));
    }
  }
  /** Drops entries whose budget ends within `waitMs` and records them in `outcomes`. */
  #dropExpired(
    entries: readonly Queued[],
    waitMs: number,
    reason: DiscardReason,
    outcomes: BatchOutcome[],
  ): readonly Queued[] {
    const expired = new Set(entries.filter((entry) => this.#remaining([entry]) <= waitMs));
    if (expired.size) outcomes.push(this.#discard([...expired], reason));
    return entries.filter((entry) => !expired.has(entry));
  }
  async #request(
    body: string,
    remaining: number,
    diagnostic: string | undefined,
    stopSignal: AbortSignal | undefined,
  ): Promise<WireResponse | undefined> {
    const controller = new AbortController();
    // Headers of a non-202 answer outlive a body that hangs or breaks, so
    // status and Retry-After still decide the retry.
    let head: WireResponse | undefined;
    // An injected transport may ignore its signal, so the race settles on abort too.
    const stopped = onAbort(stopSignal, () => {
      controller.abort();
      return head;
    });
    let timer: ReturnType<typeof setTimeout> | undefined;
    const timeout = new Promise<WireResponse | undefined>((resolve) => {
      timer = setTimeout(
        () => {
          controller.abort();
          resolve(head);
        },
        Math.min(this.#timeout, remaining),
      );
      timer.unref();
    });
    const url = new URL(this.#url);
    url.searchParams.set("sdk", `node/${SDK_VERSION}`);
    const headers = {
      "Content-Type": "application/json",
      Authorization: `Bearer ${this.#key}`,
      ...(diagnostic === undefined ? {} : { "X-Metrilark-Diagnostic": diagnostic }),
    };
    try {
      return await Promise.race([
        this.#transport({
          url,
          headers,
          body,
          signal: controller.signal,
          onHeaders: (response) => {
            if (response.status !== 202) head = { ...response, body: "" };
          },
        }),
        timeout,
        stopped.promise,
      ]);
    } catch {
      return head;
    } finally {
      clearTimeout(timer);
      stopped.dispose();
      controller.abort();
    }
  }
  async #deliver(
    queued: readonly Queued[],
    diagnostic: string | undefined,
    stop: Stop,
  ): Promise<Delivered> {
    const outcomes: BatchOutcome[] = [];
    const done = (leftover: readonly Queued[] = []): Delivered => ({ outcomes, leftover });
    let entries = queued;
    for (let attempt = 0; ; attempt += 1) {
      if (this.stopped) {
        outcomes.push(this.#discard(entries, "stopped"));
        return done();
      }
      entries = this.#dropExpired(entries, 0, "retry_budget_exhausted", outcomes);
      if (!entries.length) return done();
      if (stopReached(stop, this.#clock.monotonic())) return done(entries);
      const reply = await this.#attempt(entries, diagnostic, stop);
      if (reply.status === 400 && reply.code === "diagnostic_token_invalid") {
        // Later events go out as ordinary ones (OpenAPI ingestEvents); say so.
        if (this.#diagnostic !== undefined) this.#emit({ type: "diagnostic_token_disabled" });
        this.#diagnostic = undefined;
      }
      const final = this.#finalOutcome(reply, entries);
      if (final) {
        outcomes.push(final);
        return done();
      }
      if (stopReached(stop, this.#clock.monotonic())) return done(entries);
      const wait = this.#retryWait(reply, attempt, entries.length);
      const reason = reply.status === 202 ? "invalid_response" : "retry_budget_exhausted";
      entries = this.#dropExpired(entries, wait, reason, outcomes);
      if (!entries.length) return done();
      await this.#pause(Math.min(wait, timeLeft(stop, this.#clock.monotonic())), stop.signal);
    }
  }
  /** The clock's sleep, cut short when the flush is aborted. */
  async #pause(ms: number, signal: AbortSignal | undefined): Promise<void> {
    const aborted = onAbort(signal, () => undefined);
    try {
      await Promise.race([this.#clock.sleep(ms), aborted.promise]);
    } finally {
      aborted.dispose();
    }
  }
  /** One request; the reply carries nothing that echoes the key or the token. */
  async #attempt(
    entries: readonly Queued[],
    diagnostic: string | undefined,
    stop: Stop,
  ): Promise<Reply> {
    // Events and token stay fixed; only expired neighbors may leave a retry batch.
    const events = entries.map((entry) => entry.event);
    const body = JSON.stringify(diagnostic === undefined ? { events } : events[0]);
    const bound = Math.min(this.#remaining(entries), timeLeft(stop, this.#clock.monotonic()));
    const response = await this.#request(body, bound, diagnostic, stop.signal);
    if (!response) return NO_REPLY;
    const decoded = responseJson(response.body);
    // Ignore expand-only metadata before credential checks and public reporting.
    const projected = response.status === 202 ? parseIngestResult(decoded, events) : undefined;
    const safe = !this.#carriesSecret(response.status === 202 ? projected : decoded);
    return {
      status: response.status,
      retryAfter: headerValue(response.headers, "retry-after"),
      parsed: safe ? projected : undefined,
      code: errorCode(safe ? decoded : undefined),
    };
  }
  /** Checks decoded strings too: JSON escapes must not bypass credential suppression. */
  #carriesSecret(value: unknown): boolean {
    if (value === undefined) return false;
    const serialized = JSON.stringify(value);
    const secret = this.#diagnosticSecret;
    return (
      serialized.includes(this.#key) || (secret ? serialized.toLowerCase().includes(secret) : false)
    );
  }
  /** The batch outcome when this reply ends delivery; undefined means retry. */
  #finalOutcome(reply: Reply, entries: readonly Queued[]): BatchOutcome | undefined {
    const { status } = reply;
    if (status === undefined) return undefined;
    if (status === 410) {
      stoppedKeys.add(this.#key);
      const discarded = this.#discard(entries, "project_unavailable");
      return { ...discarded, httpStatus: status, code: "project_unavailable" };
    }
    if (status === 202) {
      // An ACK that fails validation confirms nothing and is retried.
      if (!reply.parsed) return undefined;
      const discarded = reply.parsed.results.filter(
        (result) => result.status === "conflict" || result.status === "rejected",
      ).length;
      if (discarded) this.#emit({ type: "discard", count: discarded, reason: "event_rejected" });
      return { httpStatus: status, response: reply.parsed, discarded };
    }
    // Retries go by status alone (ADR-0010 п. 7): an unknown 429 code waits like
    // rate_limited, because the contract lets the code enum grow (consilium 2-05).
    // 500 and other 5xx outside 502/503/504 end here (ADR-0002 §11).
    if (isRetryable(status)) return undefined;
    const discarded = this.#discard(entries, "http_error");
    return { ...discarded, httpStatus: status, ...(reply.code ? { code: reply.code } : {}) };
  }
  /** ADR-0002 §11: max(Retry-After, backoff); quota_exceeded waits 300 s. */
  #retryWait(reply: Reply, attempt: number, count: number): number {
    const quota = reply.status === 429 && reply.code === "quota_exceeded";
    const header = retryAfter(reply.retryAfter);
    if (header.outOfContract) this.#emit({ type: "retry_after_out_of_contract", count });
    const wait = Math.max(
      backoffMs(attempt, this.#random),
      quota ? LIMITS.quotaWaitMs : 0,
      header.ms,
    );
    if (quota) this.#emit({ type: "quota_exceeded", count, waitMs: wait });
    return wait;
  }
}

/**
 * Header lookup without regard to case: an injected transport may keep the
 * server's casing and the edge whitespace that Node's own parser drops.
 */
function headerValue(headers: Readonly<Record<string, string>>, name: string): string | undefined {
  const match = Object.keys(headers).find((key) => key.toLowerCase() === name);
  const value = match === undefined ? undefined : headers[match];
  return value === undefined ? undefined : trimOws(value);
}

function isEventList(inputs: EventInput | readonly EventInput[]): inputs is readonly EventInput[] {
  return Array.isArray(inputs);
}
