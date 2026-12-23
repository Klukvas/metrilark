import { invokeExternal } from './external';
import { createTracker, type Tracker } from './index';

// The snippet runs on customers' pages: a second copy (hardcoded plus a tag
// manager) must not double every pageview, and a misconfigured tag must not
// throw into the page. Configuration errors stay silent here; the npm API
// still throws them to the integrator.
function start(script: HTMLScriptElement, project: string): Tracker | undefined {
  try {
    const endpoint = script.dataset.endpoint ?? `${new URL(script.src).origin}/v1/events`;
    return createTracker({ project, endpoint, mode: script.dataset.mode === 'manual' ? 'manual' : 'auto' });
  } catch {
    return undefined;
  }
}

const script = document.currentScript;
// An element with id="metrilark" is also a window property, so check for a tracker.
const running = (window as unknown as { metrilark?: { track?: unknown } }).metrilark;
if (script instanceof HTMLScriptElement && script.dataset.project && typeof running?.track !== 'function') {
  const tracker = start(script, script.dataset.project);
  if (tracker) {
    const published = invokeExternal(() => Object.defineProperty(window, 'metrilark', { value: tracker, configurable: true }));
    if (published !== window) tracker.destroy();
  }
}
