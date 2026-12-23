/**
 * A read whose first answer is held: it answers what was true when it was asked,
 * but only once released — the first read of a screen still in flight while the
 * user's write goes through. Later reads answer at once.
 */
export interface HeldSource<T> {
  value: T;
  readonly reads: number;
  readonly read: () => Promise<T>;
  readonly releaseFirst: () => void;
}

export function heldSource<T>(initial: T, { holdFirst = true }: { readonly holdFirst?: boolean } = {}): HeldSource<T> {
  const first = Promise.withResolvers<void>();
  if (!holdFirst) first.resolve();
  let reads = 0;
  const source: HeldSource<T> = {
    value: initial,
    get reads() { return reads; },
    read: async () => {
      reads += 1;
      const answer = source.value;
      if (reads === 1) await first.promise;
      return answer;
    },
    releaseFirst: () => first.resolve(),
  };
  return source;
}

/**
 * The same for `fetch`: the first GET whose path ends with `path` answers the
 * body `answerOf` gives when it is asked, but only once released; every other
 * request goes to `rest`.
 */
export function heldFetch(path: string, answerOf: () => unknown, rest: (request: Request) => Response | Promise<Response>) {
  const first = Promise.withResolvers<void>();
  const state = { reads: 0 };
  const fetchImpl = async (request: Request): Promise<Response> => {
    if (request.method !== "GET" || !new URL(request.url).pathname.endsWith(path)) return rest(request);
    state.reads += 1;
    const answer = Response.json(answerOf());
    if (state.reads === 1) await first.promise;
    return answer;
  };
  return { fetchImpl, state, releaseFirst: () => first.resolve() };
}
