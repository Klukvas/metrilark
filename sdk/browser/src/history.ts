// History functions are kept detached on purpose: the SDK stores the page's
// originals and calls them with `.apply(history, args)`, never as free functions.
/* eslint-disable @typescript-eslint/unbound-method */
import { afterCommit, commit, invokeExternal } from './external';
export type NavigationSnapshot = Readonly<{ href: string; protocol: string; referrer: string; occurredAt: string; wall: number; monotonic: number }>;
export const navigationSnapshot = (): NavigationSnapshot => {
  const wall = Date.now(); const monotonic = performance.now();
  return { href: location.href, protocol: location.protocol, referrer: document.referrer, occurredAt: new Date(wall).toISOString(), wall, monotonic };
};
/** One hook per document; tracker subscribers can be removed in any order. */
let subscribers: ReadonlySet<(snapshot: NavigationSnapshot) => void> = new Set();
let restore: (() => void) | undefined;
let ensureInstalled: (() => void) | undefined;
// Keep browser/external originals separate from SDK hook epochs. A retained SDK
// function must never become the original of the next hook; opaque third-party
// wrappers stay intact and continue to own their position in the chain.
const originals = new WeakMap<History['pushState'], History['pushState']>();
const activeWrappers = new WeakSet<History['pushState']>();
export function observeNavigation(subscriber: (snapshot: NavigationSnapshot) => void): () => void {
  return commit(() => {
    const install = !subscribers.size;
    subscribers = new Set([...subscribers, subscriber]);
    if (install) {
      const browserHistory = history;
      const originalPush = originals.get(browserHistory.pushState) ?? browserHistory.pushState;
      const originalReplace = originals.get(browserHistory.replaceState) ?? browserHistory.replaceState;
      let active = true;
      let lastLocation = location.href;
      const navigation = (): void => {
        if (!active) return;
        const next = location.href;
        const changed = next.split('#')[0] !== lastLocation.split('#')[0];
        lastLocation = next;
        if (changed) commit(() => {
          // Context belongs to this transition, even when FIFO delivery waits
          // behind other callbacks that navigate again.
          const observers = [...subscribers];
          const snapshot = invokeExternal(navigationSnapshot);
          if (snapshot) observers.forEach(notify => afterCommit(() => { invokeExternal(() => notify(snapshot)); }));
        });
      };
      // Preserve the browser API's native throw behavior. Reentry may deactivate
      // this hook while the original wrapper runs; check ownership before notify.
      const push: History['pushState'] = function (...args) { invokeExternal(() => originalPush.apply(browserHistory, args), true); if (active) navigation(); };
      const replace: History['replaceState'] = function (...args) { invokeExternal(() => originalReplace.apply(browserHistory, args), true); if (active) navigation(); };
      originals.set(push, originalPush); originals.set(replace, originalReplace);
      activeWrappers.add(push); activeWrappers.add(replace);
      restore = () => {
        active = false;
        activeWrappers.delete(push); activeWrappers.delete(replace);
        // Release owned browser functions synchronously, before a callback can
        // create the next epoch and capture an inactive SDK wrapper as original.
        const currentPush = browserHistory.pushState;
        const restorePush = activeWrappers.has(currentPush) ? undefined : originals.get(currentPush);
        if (restorePush) invokeExternal(() => { browserHistory.pushState = restorePush; });
        // The first setter may have installed a fresh active epoch. Inspect
        // each slot only when releasing it, and never unwrap active ownership.
        const currentReplace = browserHistory.replaceState;
        const restoreReplace = activeWrappers.has(currentReplace) ? undefined : originals.get(currentReplace);
        if (restoreReplace) invokeExternal(() => { browserHistory.replaceState = restoreReplace; });
        afterCommit(() => {
          invokeExternal(() => removeEventListener('popstate', navigation));
        });
      };
      let pushInstalled = false; let replaceInstalled = false; let popstateInstalled = false;
      // A wrapper can create another tracker before forwarding registration.
      // Every observer helps finish pending work; registering the same native
      // callback twice is idempotent. Only a returned registration is complete.
      ensureInstalled = () => {
        if (active && !pushInstalled) invokeExternal(() => { browserHistory.pushState = push; pushInstalled = true; });
        if (active && !replaceInstalled) invokeExternal(() => { browserHistory.replaceState = replace; replaceInstalled = true; });
        if (active && !popstateInstalled) invokeExternal(() => { addEventListener('popstate', navigation); popstateInstalled = true; });
      };
    }
    ensureInstalled?.();
    return () => commit(() => {
      if (!subscribers.has(subscriber)) return;
      subscribers = new Set([...subscribers].filter(other => other !== subscriber));
      if (!subscribers.size) { const cleanup = restore; restore = undefined; ensureInstalled = undefined; cleanup?.(); }
    });
  });
}
