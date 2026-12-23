"use client";

import { usePathname } from "next/navigation";
import { useEffect, useId, useRef, useState, useSyncExternalStore, type MouseEvent, type ReactNode } from "react";

import { BillingStateBanner } from "@/components/billing/billing-state-banner";
import { OrganizationDeletionBanner } from "@/components/deletion/deletion-banner";
import { NoticeProvider } from "@/components/shell/notice";
import { OfflineBanner } from "@/components/shell/offline-banner";
import { OrgSwitcher } from "@/components/shell/org-switcher";
import { ProjectAwareSidebar } from "@/components/shell/project-aware-sidebar";
import { ThemeSwitcher } from "@/components/shell/theme-switcher";
import { SessionWatcher } from "@/lib/session/session-watcher";
import type { Theme } from "@/lib/theme/theme";

interface AppShellProps {
  readonly organizationId: string;
  readonly theme: Theme;
  readonly children: ReactNode;
}

const DESKTOP_QUERY = "(min-width: 768px)";

function subscribeToDesktop(onChange: () => void): () => void {
  const query = window.matchMedia(DESKTOP_QUERY);
  query.addEventListener("change", onChange);
  return () => query.removeEventListener("change", onChange);
}

/** True on desktop widths; false on the server and on narrow screens. */
function useIsDesktop(): boolean {
  return useSyncExternalStore(
    subscribeToDesktop,
    () => window.matchMedia(DESKTOP_QUERY).matches,
    () => false,
  );
}

/**
 * Desktop: a 224 px sidebar next to the work area. Below 768 px the sidebar
 * becomes a drawer: opened by a button, closed by Escape, by following a link
 * or by widening the window past the breakpoint, with focus back on the
 * button (plan, «Адаптивность и состояния»).
 */
export function AppShell({ organizationId, theme, children }: AppShellProps) {
  const drawerId = useId();
  const pathname = usePathname();
  const isDesktop = useIsDesktop();
  // The drawer belongs to the page it was opened on, so navigating closes it
  // without an effect that resets state.
  const [openedOn, setOpenedOn] = useState<string | null>(null);
  const isDrawerOpen = !isDesktop && openedOn === pathname;
  const toggleRef = useRef<HTMLButtonElement>(null);
  const drawerRef = useRef<HTMLDivElement>(null);

  const closeDrawer = (returnFocus: boolean) => {
    setOpenedOn(null);
    if (returnFocus) {
      toggleRef.current?.focus();
    }
  };

  // Reaching the desktop width forgets an open drawer, so narrowing the
  // window again does not bring it back by itself.
  useEffect(() => {
    const query = window.matchMedia(DESKTOP_QUERY);
    const onChange = () => {
      if (query.matches) {
        setOpenedOn(null);
      }
    };
    query.addEventListener("change", onChange);
    return () => query.removeEventListener("change", onChange);
  }, []);

  useEffect(() => {
    if (!isDrawerOpen) {
      return;
    }
    drawerRef.current?.querySelector<HTMLElement>("button, a")?.focus();
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.key === "Escape") {
        setOpenedOn(null);
        toggleRef.current?.focus();
      }
    };
    document.addEventListener("keydown", onKeyDown);
    return () => document.removeEventListener("keydown", onKeyDown);
  }, [isDrawerOpen]);

  // Any link chosen in the drawer closes it, the current page included.
  const onDrawerClick = (event: MouseEvent<HTMLDivElement>) => {
    if (isDrawerOpen && event.target instanceof Element && event.target.closest("a") !== null) {
      closeDrawer(true);
    }
  };

  return (
    <NoticeProvider>
      {/* Only the signed-in zone polls the session: on /login a 401 must not
          send the page to /login again. */}
      <SessionWatcher />
      <a
        href="#content"
        className="sr-only focus:not-sr-only focus:fixed focus:left-2 focus:top-2 focus:z-50 focus:rounded-control focus:bg-surface focus:px-3 focus:py-2"
      >
        К содержимому
      </a>
      <div className="min-h-dvh md:grid md:grid-cols-[224px_minmax(0,1fr)]">
        <header className="flex items-center justify-between border-b border-border bg-surface px-4 py-3 md:hidden">
          <span className="font-semibold">Metrilark</span>
          <button
            ref={toggleRef}
            type="button"
            aria-expanded={isDrawerOpen}
            aria-controls={drawerId}
            onClick={() => (isDrawerOpen ? closeDrawer(false) : setOpenedOn(pathname))}
            className="min-h-11 rounded-control border border-control-border px-3 text-sm"
          >
            {isDrawerOpen ? "Закрыть меню" : "Меню"}
          </button>
        </header>
        {/* In the page flow under the header on narrow screens, so its top
            does not depend on the header height or the text size. */}
        <div
          id={drawerId}
          ref={drawerRef}
          onClick={onDrawerClick}
          className={`${isDrawerOpen ? "flex" : "hidden"} flex-col gap-6 border-b border-border bg-surface p-4 md:sticky md:top-0 md:flex md:h-dvh md:overflow-y-auto md:border-b-0 md:border-r`}
        >
          <span className="hidden font-semibold md:block">Metrilark</span>
          <OrgSwitcher organizationId={organizationId} />
          <ProjectAwareSidebar organizationId={organizationId} />
          <div className="mt-auto">
            <ThemeSwitcher initial={theme} />
          </div>
        </div>
        <main id="content" tabIndex={-1} className="min-w-0 p-4 md:p-6" inert={isDrawerOpen ? true : undefined}>
          <OfflineBanner />
          <OrganizationDeletionBanner organizationId={organizationId} />
          <BillingStateBanner organizationId={organizationId} />
          {children}
        </main>
      </div>
    </NoticeProvider>
  );
}
