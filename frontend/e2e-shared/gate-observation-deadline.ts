export type GateFailurePhase = "fetch" | "body" | "redirect" | "fulfill" | "deadline";
export type GateFailureClass = "route-already-handled" | "response-disposed" | "context-closed" | "transport" | "unknown";

class GateObservationFailure extends Error {
  constructor(readonly phase: GateFailurePhase, readonly failureClass: GateFailureClass) {
    super(`gate observation failed (phase=${phase}, class=${failureClass})`);
  }
}

/** Native messages are inspected privately and replaced by a closed vocabulary. */
export function gateFailure(error: unknown, phase: GateFailurePhase): Error {
  if (error instanceof GateObservationFailure) return error;
  const message = error instanceof Error ? error.message : "";
  const code = typeof error === "object" && error !== null && "code" in error && typeof error.code === "string" ? error.code : "";
  const failureClass: GateFailureClass = /route.*already handled/i.test(message) ? "route-already-handled"
    : /response.*disposed|disposed.*response/i.test(message) ? "response-disposed"
    : /(?:context|browser|target|page).*(?:closed|disposed)/i.test(message) ? "context-closed"
    : /ECONN|ENOTFOUND|ETIMEDOUT|socket|network|connection|transport/i.test(`${code} ${message}`) ? "transport" : "unknown";
  return new GateObservationFailure(phase, failureClass);
}

export function gateFailureProblem(error: unknown, phase: GateFailurePhase): string {
  return gateFailure(error, phase).message.replace("gate observation failed", "routed fetch failed");
}

/** Bound every asynchronous step by the original operation deadline. */
export function gateBeforeDeadline<T>(work: () => Promise<T>, deadline: number, phase: GateFailurePhase = "deadline"): Promise<T> {
  const remaining = deadline - Date.now();
  if (remaining <= 0) return Promise.reject(new GateObservationFailure("deadline", "unknown"));
  let timer: ReturnType<typeof setTimeout> | undefined;
  const timeout = new Promise<never>((_resolve, reject) => {
    timer = setTimeout(() => reject(new GateObservationFailure("deadline", "unknown")), remaining);
  });
  try {
    return Promise.race([work().catch((error: unknown) => { throw gateFailure(error, phase); }), timeout])
      .finally(() => clearTimeout(timer));
  } catch (error) {
    clearTimeout(timer);
    return Promise.reject(gateFailure(error, phase));
  }
}
