/**
 * Commit all shared state, ownership, timers and budgets before invoking external
 * code. Nested commits queue immutable effects; reentry appends behind effects
 * already committed, so a callback cannot interrupt a batch of notifications.
 */
let depth = 0;
let delivering = false;
let effects: readonly (() => void)[] = [];
export function commit<T>(change: () => T): T {
  depth += 1;
  try { return change(); }
  finally {
    depth -= 1;
    if (!depth && !delivering) {
      delivering = true;
      try {
        while (effects.length) {
          const next = effects[0]; effects = effects.slice(1);
          if (next) invokeExternal(next);
        }
      } finally { delivering = false; }
    }
  }
}
export function afterCommit(effect: () => void): void {
  effects = [...effects, effect];
  if (!depth && !delivering) commit(() => {});
}
/** Normalize thenables once, observe rejection, and preserve caller-owned await errors. */
export function invokeExternal<T>(operation: () => T, propagate = false): T | undefined {
  try {
    const value = operation();
    const then = value !== null && (typeof value === 'object' || typeof value === 'function') && 'then' in value ? value.then : undefined;
    if (typeof then === 'function') {
      // Capture the getter once; assimilating the original would read it again.
      const promise = Promise.resolve({ then: (resolve: (result: unknown) => void, reject: (reason: unknown) => void): void => { then.call(value, resolve, reject); } });
      void promise.catch(() => undefined);
      return promise as T;
    }
    return value;
  } catch (error) { if (propagate) throw error; return undefined; }
}
export function notifyExternal(callback: (() => unknown) | undefined): void {
  if (callback) afterCommit(() => { invokeExternal(callback); });
}
