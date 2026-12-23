import { parseOrganizationId } from "@/lib/url/ids";

/**
 * Cross-tab notice about the end of a session or a change of access
 * (ADR-0003 п. 6, п. 13). It only speeds things up: the server-side revocation
 * and the 30-second poll are what the guarantee rests on.
 */

export const SESSION_CHANNEL = "metrilark-session";

/**
 * `lostOrganizationId` is set only when the sending tab found the organization
 * it had open gone: a tab with the same organization open ends on «Нет доступа»
 * too. It lives in this message only; no tab stores or shows it.
 */
export type SessionNotice =
  | { readonly type: "logout" }
  | { readonly type: "access_changed"; readonly lostOrganizationId?: string };

/**
 * Another tab of the same origin is the only sender, but the payload is still
 * checked before it can trigger a navigation. An id that is not a valid
 * organization id is dropped and the notice stays a plain change of access.
 */
function toSessionNotice(value: unknown): SessionNotice | null {
  if (typeof value !== "object" || value === null) {
    return null;
  }
  const { type, lostOrganizationId } = value as { type?: unknown; lostOrganizationId?: unknown };
  if (type === "logout") {
    return { type };
  }
  if (type !== "access_changed") {
    return null;
  }
  const organizationId = typeof lostOrganizationId === "string" ? parseOrganizationId(lostOrganizationId) : null;
  return organizationId === null ? { type } : { type, lostOrganizationId: organizationId };
}

function openChannel(): BroadcastChannel | null {
  return typeof BroadcastChannel === "undefined" ? null : new BroadcastChannel(SESSION_CHANNEL);
}

export function announce(notice: SessionNotice): void {
  const channel = openChannel();
  if (channel === null) {
    return;
  }
  channel.postMessage(notice);
  channel.close();
}

/** Subscribes to notices from other tabs; returns the unsubscribe function. */
export function listen(onNotice: (notice: SessionNotice) => void): () => void {
  const channel = openChannel();
  if (channel === null) {
    return () => undefined;
  }
  channel.onmessage = (event: MessageEvent<unknown>) => {
    const notice = toSessionNotice(event.data);
    if (notice !== null) {
      onNotice(notice);
    }
  };
  return () => channel.close();
}
