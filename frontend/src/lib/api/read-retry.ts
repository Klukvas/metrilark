import type { BaseFetch } from "@/lib/api/csrf-fetch";
import { retryAfterMs } from "@/lib/api/retry-after";

export const READ_RETRY_LIMIT = 3;
export const READ_RETRY_BUDGET_MS = 30_000;
export const READ_RETRY_WAIT_MS = 10_000;

function abortReason(signal: AbortSignal): Error {
  const reason: unknown = signal.reason;
  return reason instanceof Error || reason instanceof DOMException ? reason : new DOMException("Aborted", "AbortError");
}

function discard(response: Response): void {
  void response.body?.cancel().catch(() => {
    // Discarded bodies are best-effort cleanup; cancellation must not replace the result.
  });
}

function pause(milliseconds: number, signal: AbortSignal): Promise<void> {
  return new Promise((resolve, reject) => {
    const abort = () => { clearTimeout(timer); signal.removeEventListener("abort", abort); reject(abortReason(signal)); };
    const timer = setTimeout(() => { signal.removeEventListener("abort", abort); resolve(); }, milliseconds);
    if (signal.aborted) abort();
    else signal.addEventListener("abort", abort, { once: true });
  });
}

async function untilAborted<T>(pending: Promise<T>, signal: AbortSignal): Promise<T> {
  let abort = () => {};
  const interrupted = new Promise<never>((_, reject) => {
    abort = () => reject(abortReason(signal));
    if (signal.aborted) abort();
    else signal.addEventListener("abort", abort, { once: true });
  });
  try {
    // The race also bounds transports that do not settle when their signal aborts.
    return await Promise.race([pending, interrupted]);
  } finally {
    signal.removeEventListener("abort", abort);
  }
}

async function bufferResponse(response: Response, signal: AbortSignal): Promise<Response> {
  signal.throwIfAborted();
  if (!response.body) return response;
  const reader = response.body.getReader();
  const cancel = () => {
    void reader.cancel(signal.reason).catch(() => {
      // Transport cancellation must not replace the caller's abort or retry deadline.
    });
  };
  signal.addEventListener("abort", cancel, { once: true });
  try {
    const chunks: BlobPart[] = [];
    while (true) {
      const { done, value } = await untilAborted(reader.read(), signal);
      if (done) break;
      chunks.push(value);
    }
    signal.throwIfAborted();
    const buffered = new Response(new Blob(chunks), { status: response.status, statusText: response.statusText, headers: response.headers });
    // A replacement body should not change the transport's response metadata.
    Object.defineProperties(buffered, {
      url: { value: response.url }, redirected: { value: response.redirected }, type: { value: response.type },
    });
    return buffered;
  } finally {
    signal.removeEventListener("abort", cancel);
    reader.releaseLock();
  }
}

async function retryFetch(fetchImpl: BaseFetch, request: Request, signal: AbortSignal): Promise<Response> {
  signal.throwIfAborted();
  const controller = new AbortController();
  const abort = () => controller.abort(signal.reason);
  signal.addEventListener("abort", abort, { once: true });
  try {
    const attempt = new Request(request, { signal: AbortSignal.any([request.signal, controller.signal]) });
    const pending = fetchImpl(attempt).then((response) => {
      if (controller.signal.aborted) discard(response);
      return response;
    });
    const response = await untilAborted(pending, signal);
    return await bufferResponse(response, signal);
  } finally {
    // Only a completely buffered 503 can become the fallback for a later timeout.
    signal.removeEventListener("abort", abort);
  }
}

/** Retry only reads. Each request owns its count, elapsed budget and abort signal. */
export function createReadRetryFetch(fetchImpl: BaseFetch): BaseFetch {
  return async (request) => {
    request.signal.throwIfAborted();
    const started = Date.now();
    let response = await fetchImpl(request.clone());
    if (request.method !== "GET") return response;
    request.signal.throwIfAborted();
    if (response.status !== 503) return response;
    // The initial attempt keeps ordinary network semantics, including body reading.
    // Its complete body is the fallback, and its elapsed time still spends the budget.
    response = await bufferResponse(response, request.signal);
    const remaining = READ_RETRY_BUDGET_MS - (Date.now() - started);
    if (remaining <= 0) return response;

    const deadline = new DOMException("Retry deadline exceeded", "TimeoutError");
    const controller = new AbortController();
    const signal = AbortSignal.any([request.signal, controller.signal]);
    const timer = setTimeout(() => controller.abort(deadline), remaining);
    try {
      for (let count = 0; count < READ_RETRY_LIMIT && response.status === 503; count += 1) {
        signal.throwIfAborted();
        const requested = retryAfterMs(response.headers.get("Retry-After"));
        // At the 10s boundary the cap takes precedence over jitter.
        const wait = Math.min(requested + Math.floor(Math.random() * 101), READ_RETRY_WAIT_MS);
        if (requested > READ_RETRY_WAIT_MS || Date.now() - started + wait >= READ_RETRY_BUDGET_MS) break;
        await pause(wait, signal);
        if (Date.now() - started >= READ_RETRY_BUDGET_MS) break;
        const next = await retryFetch(fetchImpl, request, signal);
        if (next !== response) discard(response);
        response = next;
      }
      request.signal.throwIfAborted();
      return response;
    } catch (error) {
      if (!request.signal.aborted && error === deadline) return response;
      discard(response);
      request.signal.throwIfAborted();
      throw error;
    } finally {
      clearTimeout(timer);
    }
  };
}
