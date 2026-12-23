/** Admission closes synchronously; accepted work owns its original deadline. */
export function createGateRouteDrain() {
  const pending = new Set<Promise<unknown>>();
  let accepting = true;
  let stopped: Promise<void> | undefined;
  return {
    accepting: () => accepting,
    track<T>(work: Promise<T>): Promise<T> {
      pending.add(work);
      void work.finally(() => pending.delete(work)).catch(() => undefined);
      return work;
    },
    stop(cleanup: () => Promise<void>): Promise<void> {
      if (stopped) return stopped;
      accepting = false;
      stopped = (async () => {
        // Accepted handlers may add a native redirect tail while settling.
        while (pending.size) await Promise.allSettled([...pending]);
        await cleanup();
      })();
      return stopped;
    },
  };
}
