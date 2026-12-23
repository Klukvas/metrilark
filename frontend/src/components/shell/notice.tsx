"use client";

import { createContext, use, useCallback, useEffect, useState, type ReactNode } from "react";

/**
 * One polite live region for short shell notices, for example "filters on
 * project properties were reset" after a project switch (plan; 1-07 council,
 * UI/UX: announce via `role="status"`, keep focus on the switcher).
 * Every notice gets its own id, so the same text said twice is announced
 * twice; it hides itself after a while or by the button.
 */

const NoticeContext = createContext<(message: string) => void>(() => undefined);
const HIDE_AFTER_MS = 10_000;

interface Notice {
  readonly id: number;
  readonly text: string;
}

export function useNotice(): (message: string) => void {
  return use(NoticeContext);
}

export function NoticeProvider({ children }: { readonly children: ReactNode }) {
  const [notice, setNotice] = useState<Notice | null>(null);
  const show = useCallback((text: string) => setNotice((previous) => ({ id: (previous?.id ?? 0) + 1, text })), []);

  useEffect(() => {
    if (notice === null) {
      return;
    }
    const timer = window.setTimeout(() => setNotice(null), HIDE_AFTER_MS);
    return () => window.clearTimeout(timer);
  }, [notice]);

  return (
    <NoticeContext value={show}>
      {children}
      <div role="status" aria-live="polite" className="fixed bottom-4 left-1/2 z-50 -translate-x-1/2">
        {notice === null ? null : (
          <p key={notice.id} className="flex items-center gap-3 rounded-control border border-control-border bg-surface px-4 py-2 text-sm shadow-sm">
            <span>{notice.text}</span>
            <button type="button" className="underline" onClick={() => setNotice(null)}>
              Скрыть
            </button>
          </p>
        )}
      </div>
    </NoticeContext>
  );
}
