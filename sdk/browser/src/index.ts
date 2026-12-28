import { afterCommit, commit, invokeExternal, notifyExternal } from './external';
import { navigationSnapshot, observeNavigation, type NavigationSnapshot } from './history';
import { byteLength, DIAGNOSTIC_TOKEN_PATTERN, LIMITS, PUBLIC_ID_PATTERN } from './limits';
import { isDocumentVisible } from './page-time';
import { cleanProperties, cleanReferrer, cleanUrlStructure, transportUrl } from './privacy';
import { EventQueue, VERSION } from './queue';
import { uuidv7 } from './uuid';
import type { ClientEvent, Notice, Options, PrivacyDiagnostics, Properties } from './types';
export type { Options, Notice, Result, Properties, PrivacyDiagnostics } from './types';
export { VERSION };
export type Tracker = Readonly<{ track: (name: string, properties?: Properties) => string | undefined; pageview: () => string | undefined; flush: () => Promise<void>; destroy: () => void; diagnostics: () => PrivacyDiagnostics }>;
const unavailableProjects = new Set<string>();
const pageQueues = new Map<string, ReadonlySet<EventQueue>>();
let pageHidden = false;
let takingDiagnostic = false;
type LifecycleListeners = Readonly<{ hide: () => void; show: () => void; visibility: () => void; online: () => void; document: Document; ensureInstalled: () => void }>;
let lifecycle: LifecycleListeners | undefined;
const hide = (): void => commit(() => {
  if (pageHidden) return;
  pageHidden = true;
  let budget: Readonly<{ bytes: number; events: number }> = { bytes: LIMITS.beaconBytes, events: LIMITS.batchEvents };
  const queues = [...pageQueues.values()].flatMap(set => [...set]);
  queues.forEach(queue => queue.pageTime.pause(true));
  // The one beacon goes to a tracker with events; a report alone never takes it from them.
  for (const queue of [...queues.filter(queue => queue.hasBeaconEvents()), ...queues.filter(queue => !queue.hasBeaconEvents())]) {
    const used = queue.pagehide(budget);
    // One sendBeacon call per pagehide across every tracker/project.
    if (used.events) budget = { bytes: 0, events: 0 };
  }
});
const show = (): void => commit(() => {
  pageHidden = false;
  pageQueues.forEach(queues => queues.forEach(queue => { queue.pageshow(); queue.pageTime.resume(); }));
  if (!pageQueues.size) {
    const previous = lifecycle; lifecycle = undefined;
    if (previous) removeLifecycle(previous);
  }
});
function removeLifecycle(listeners: LifecycleListeners, keepShow = false): void {
  afterCommit(() => { invokeExternal(() => removeEventListener('pagehide', listeners.hide)); });
  if (!keepShow) afterCommit(() => { invokeExternal(() => removeEventListener('pageshow', listeners.show)); });
  afterCommit(() => { invokeExternal(() => listeners.document.removeEventListener('visibilitychange', listeners.visibility)); });
  afterCommit(() => { invokeExternal(() => removeEventListener('online', listeners.online)); });
}
function installLifecycle(): void {
  const previous = lifecycle;
  let hideInstalled = false; let showInstalled = false; let visibilityInstalled = false; let onlineInstalled = false;
  // Every registration owns distinct callbacks: a reentrant remove of the old
  // epoch cannot remove listeners installed by a newly created tracker.
  const listeners: LifecycleListeners = {
    hide: () => { if (lifecycle === listeners) hide(); },
    show: () => { if (lifecycle === listeners) show(); },
    visibility: () => {
      if (lifecycle !== listeners) return;
      if (isDocumentVisible()) {
        // After pagehide only pageshow restarts the clock.
        if (!pageHidden) pageQueues.forEach(queues => queues.forEach(queue => { queue.pageTime.resume(); }));
        return;
      }
      // Visibility only requests the ordinary transport; pagehide alone owns
      // the document's single beacon budget and hidden/bfcache state.
      commit(() => { pageQueues.forEach(queues => queues.forEach(queue => { queue.pageTime.pause(false); afterCommit(() => { void invokeExternal(() => queue.flush()); }); })); });
    },
    online: () => { if (lifecycle === listeners) commit(() => { pageQueues.forEach(queues => queues.forEach(queue => { queue.online(); })); }); },
    document,
    ensureInstalled: () => {
      // A nested create may run while one of these registrations is still in
      // its wrapper. Help finish it synchronously, using the same callbacks.
      if (lifecycle === listeners && !hideInstalled) invokeExternal(() => { addEventListener('pagehide', listeners.hide); hideInstalled = true; });
      if (lifecycle === listeners && !showInstalled) invokeExternal(() => { addEventListener('pageshow', listeners.show); showInstalled = true; });
      if (lifecycle === listeners && !visibilityInstalled) invokeExternal(() => { listeners.document.addEventListener('visibilitychange', listeners.visibility); visibilityInstalled = true; });
      if (lifecycle === listeners && !onlineInstalled) invokeExternal(() => { addEventListener('online', listeners.online); onlineInstalled = true; });
    },
  };
  lifecycle = listeners;
  listeners.ensureInstalled();
  if (previous) removeLifecycle(previous);
}
type DiagnosticFragment = Readonly<{ kind: 'none' } | { kind: 'invalid' } | { kind: 'token'; token: string }>;
function takeDiagnosticFragment(): DiagnosticFragment {
  if (takingDiagnostic) return { kind: 'none' };
  const fragment = location.hash.slice(1);
  const parameters = new URLSearchParams(fragment);
  const diagnostic = parameters.get('mlk_diag');
  if (parameters.has('mlk_diag')) {
    const remaining = fragment.split('&').filter(part => !new URLSearchParams(part).has('mlk_diag')).join('&');
    takingDiagnostic = true;
    try { invokeExternal(() => history.replaceState(history.state, '', `${location.href.split('#')[0]}${remaining ? `#${remaining}` : ''}`)); }
    finally { takingDiagnostic = false; }
  }
  if (diagnostic === null) return { kind: 'none' };
  // A malformed token never reaches the network: it is no diagnostic check (council 2-04, D1).
  return DIAGNOSTIC_TOKEN_PATTERN.test(diagnostic) ? { kind: 'token', token: diagnostic } : { kind: 'invalid' };
}
export function createTracker(options: Options): Tracker {
  return commit(() => {
    const endpoint = new URL(options.endpoint);
    if (!['https:', 'http:'].includes(endpoint.protocol) || endpoint.username || endpoint.password || endpoint.search || endpoint.hash || endpoint.pathname !== '/v1/events'
      || endpoint.protocol === 'http:' && !['localhost', '127.0.0.1', '[::1]'].includes(endpoint.hostname)) throw new Error('invalid_endpoint');
    if (/[^A-Za-z0-9_]/.test(options.project)) throw new Error('invalid_project');
    const project = options.project.toLowerCase();
    if (!PUBLIC_ID_PATTERN.test(project)) throw new Error('invalid_project');
    const queue = new EventQueue({ ...options, project, onTerminal: code => {
      unavailableProjects.add(project);
      queue.stop(code);
      pageQueues.get(project)?.forEach(other => other.stop(code));
    } });
    const firstQueue = !pageQueues.size;
    pageQueues.set(project, new Set([...(pageQueues.get(project) ?? []), queue]));
    if (firstQueue) installLifecycle(); else lifecycle?.ensureInstalled();
    if (pageHidden) queue.pagehide({ bytes: 0, events: 0 });
    if (unavailableProjects.has(project)) queue.stop('project_stopped');
    const notify = (notice: Notice): void => notifyExternal(options.onResult ? () => options.onResult?.(notice) : undefined);
    let diagnostics: PrivacyDiagnostics = { excludedUrlParameters: 0, omittedUrls: 0 };
    const collect = (name: string, properties?: Properties, diagnosticToken?: string, context?: NavigationSnapshot): string | undefined => commit(() => {
      if (!['https:', 'http:'].includes(context?.protocol ?? location.protocol)) return undefined;
      if (typeof name !== 'string' || !name.length || name.length > LIMITS.eventNameLength || /[^A-Za-z0-9_.:-]/.test(name)) { notify({ status: 'dropped', code: 'invalid_name' }); return undefined; }
      try {
        const snapshot = context ?? navigationSnapshot();
        // A new pageview ends the previous one, even if the new one is then refused.
        if (name === 'pageview') { queue.pageTime.pause(true, snapshot.monotonic); queue.pageTime.end(); }
        const referrer = cleanReferrer(snapshot.referrer);
        let prepared: ReturnType<typeof transportUrl> | undefined;
        try { prepared = transportUrl(cleanUrlStructure(snapshot.href)); } catch { /* Invalid URL is optional; retain the event without a raw fallback. */ }
        const event: ClientEvent = { schema_version: 1, event_id: uuidv7(), name, occurred_at: snapshot.occurredAt, ...(prepared?.url ? { url: prepared.url } : {}), ...(referrer ? { referrer } : {}), ...(properties ? { properties: cleanProperties(properties) } : {}) };
        if (byteLength(event.url ?? '') > LIMITS.urlBytes || byteLength(event.referrer ?? '') > LIMITS.urlBytes) throw new Error('invalid_event');
        const queued = queue.enqueue(event, diagnosticToken, snapshot);
        // A diagnostic pageview has no reports: the server refuses them with a token.
        if (queued && name === 'pageview' && !diagnosticToken) queue.pageTime.start(event.event_id, snapshot.wall, snapshot.monotonic);
        if (queued) diagnostics = { excludedUrlParameters: Math.min(Number.MAX_SAFE_INTEGER, diagnostics.excludedUrlParameters + (prepared?.excludedParameters ?? 0)), omittedUrls: Math.min(Number.MAX_SAFE_INTEGER, diagnostics.omittedUrls + (prepared?.url ? 0 : 1)) };
        if (queued && event.properties && Object.values(event.properties).some(value => typeof value === 'number' && Number.isInteger(value) && Math.abs(value) >= LIMITS.numericIdentifierWarningThreshold)) notify({ event_id: event.event_id, status: 'warning', code: 'numeric_identifier_warning' });
        return queued ? event.event_id : undefined;
      } catch { notify({ status: 'dropped', code: 'invalid_event' }); return undefined; }
    });
    const track = (name: string, properties?: Properties): string | undefined => collect(name, properties);
    const pageview = (): string | undefined => track('pageview');
    const unsubscribeNavigation = options.mode === 'manual' ? () => {} : observeNavigation(snapshot => { collect('pageview', undefined, undefined, snapshot); });
    // Wrapped replaceState can reenter the SDK: all subscriptions and ownership
    // must already be committed before removing the diagnostic fragment.
    const diagnostic = takeDiagnosticFragment();
    if (diagnostic.kind === 'invalid') notify({ status: 'dropped', code: 'diagnostic_token_invalid' });
    if (diagnostic.kind === 'token') collect('pageview', undefined, diagnostic.token);
    else if (options.mode !== 'manual') pageview();
    return { track, pageview, diagnostics: () => ({ ...diagnostics }), flush: () => queue.flush(), destroy: () => commit(() => {
      queue.stop();
      const remaining = new Set([...(pageQueues.get(project) ?? [])].filter(other => other !== queue));
      if (remaining.size) pageQueues.set(project, remaining); else pageQueues.delete(project);
      if (!pageQueues.size) {
        const previous = lifecycle;
        // Keep this epoch's restore listener while hidden; the next registration
        // replaces it with distinct callbacks without reopening the hide budget.
        if (!pageHidden) lifecycle = undefined;
        if (previous) removeLifecycle(previous, pageHidden);
      }
      unsubscribeNavigation();
    }) };
  });
}
