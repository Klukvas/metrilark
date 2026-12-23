"use client";

import { onlineManager } from "@tanstack/react-query";
import { useSyncExternalStore } from "react";

const subscribe = (onChange: () => void): (() => void) => onlineManager.subscribe(onChange);
const isOnlineNow = (): boolean => onlineManager.isOnline();
// The server always renders the online shell, so a hydrated page matches the reference pixels.
const isOnlineOnServer = (): boolean => true;

/**
 * «Нет соединения» (stage-4-screens.md, «Офлайн»). The only source is react-query's
 * `onlineManager` (decision 2026-12-10, 4-01 S1): queries pause while it is offline
 * and resume by themselves when the network returns, so the banner only says so.
 * Online, nothing is rendered.
 */
export function OfflineBanner() {
  const isOnline = useSyncExternalStore(subscribe, isOnlineNow, isOnlineOnServer);
  if (isOnline) return null;
  return <div role="status" className="mb-4 rounded-card border border-warning bg-warning-subtle p-3 text-sm">
    <p className="font-semibold">Нет соединения</p>
    <p className="text-text-secondary">Данные обновятся, когда сеть вернётся.</p>
  </div>;
}
