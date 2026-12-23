"use client";

import { useQuery } from "@tanstack/react-query";
import { useEffect, useState } from "react";

import { useServices } from "@/lib/services";
import { createAuthzTracker } from "@/lib/session/access-loss";
import { listen } from "@/lib/session/broadcast";
import { sessionQueryOptions } from "@/lib/session/session-query";
import { ErrorBlock } from "@/components/states";

/**
 * Keeps a signed-in tab in step with the server session (ADR-0003 п. 6):
 * refreshes the CSRF token, notices a new `authz_version`, follows logout and
 * access changes announced by other tabs, and reloads a page the browser
 * restores from the back/forward cache. Mounted only in the signed-in zone.
 */
export function SessionWatcher() {
  const { api, csrfTokenRef, loseAccess } = useServices();
  const [authzChanged] = useState(createAuthzTracker);
  const session = useQuery(sessionQueryOptions(api));

  useEffect(() => {
    if (session.data === undefined) {
      return;
    }
    csrfTokenRef.current = session.data.csrf_token;
    if (authzChanged(session.data.authz_version)) {
      loseAccess("access_changed");
    }
  }, [session.data, csrfTokenRef, authzChanged, loseAccess]);

  useEffect(
    () =>
      listen((notice) => {
        if (notice.type === "logout") loseAccess("session_ended", true);
        else loseAccess("access_changed", true, notice.lostOrganizationId);
      }),
    [loseAccess],
  );

  // Chrome keeps even `no-store` pages in the back/forward cache. A restored
  // private page is reloaded instead of showing data the user may have lost
  // access to in the meantime; the reload runs every access check again.
  useEffect(() => {
    const onPageShow = (event: PageTransitionEvent) => {
      if (event.persisted) {
        window.location.reload();
      }
    };
    window.addEventListener("pageshow", onPageShow);
    return () => window.removeEventListener("pageshow", onPageShow);
  }, []);

  return session.isError ? <div className="mb-4"><ErrorBlock context="general" error={session.error} onRetry={() => void session.refetch()} /></div> : null;
}
