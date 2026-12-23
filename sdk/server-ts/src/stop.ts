/** How long a flush may run: an optional abort signal and a monotonic deadline. */
export type FlushOptions = Readonly<{ timeoutMs?: number; signal?: AbortSignal }>;
export type Stop = Readonly<{ signal: AbortSignal | undefined; deadline: number }>;
export const MAX_FLUSH_TIMEOUT_MS = 72 * 60 * 60 * 1_000;

export function stopFrom(options: FlushOptions, now: number): Stop {
  const { timeoutMs, signal } = options;
  // Node fires a setTimeout above 2^31-1 ms after 1 ms; 72 h is the longest
  // retry budget anyway.
  if (
    timeoutMs !== undefined &&
    !(typeof timeoutMs === "number" && timeoutMs > 0 && timeoutMs <= MAX_FLUSH_TIMEOUT_MS)
  )
    throw new Error("Invalid timeout");
  if (signal !== undefined && !(signal instanceof AbortSignal)) throw new Error("Invalid signal");
  return { signal, deadline: timeoutMs === undefined ? Infinity : now + timeoutMs };
}

export function stopReached(stop: Stop, now: number): boolean {
  return stop.signal?.aborted === true || now >= stop.deadline;
}

/** Milliseconds left before the deadline; Infinity without one. */
export function timeLeft(stop: Stop, now: number): number {
  return Math.max(0, stop.deadline - now);
}

/**
 * Settles with `value` once `signal` aborts. `dispose` removes the listener,
 * so a long-lived signal does not collect one per request.
 */
export function onAbort<T>(
  signal: AbortSignal | undefined,
  value: () => T,
): Readonly<{ promise: Promise<T>; dispose: () => void }> {
  if (signal === undefined)
    return { promise: new Promise<T>(() => undefined), dispose: () => undefined };
  let listener: (() => void) | undefined;
  const promise = new Promise<T>((resolve) => {
    listener = () => {
      resolve(value());
    };
    if (signal.aborted) listener();
    else signal.addEventListener("abort", listener, { once: true });
  });
  return {
    promise,
    dispose: () => {
      if (listener) signal.removeEventListener("abort", listener);
    },
  };
}
