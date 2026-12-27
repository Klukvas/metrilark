"use client";

import { useQuery } from "@tanstack/react-query";
import { usePathname, useRouter } from "next/navigation";
import { startTransition, useEffect, useOptimistic, useRef, useState } from "react";

import { AuthDialog, type AuthTab } from "@/components/auth/auth-dialog";
import { HomeFrame, HomeRedirect } from "@/app/home-redirect";
import { StartPage } from "@/components/start/start-page";
import { ErrorBlock, LoadingBlock } from "@/components/states";
import { useServices } from "@/lib/services";
import { sessionPresenceQueryOptions } from "@/lib/session/session-presence";

type StartView = "start" | AuthTab;

const AUTH_PATHS: Readonly<Record<AuthTab, string>> = { login: "/login", register: "/register" };

/** `?next=` must survive a look at the other tab. */
function withCurrentQuery(pathname: string): string {
  return `${pathname}${window.location.search}`;
}

function viewOf(pathname: string): StartView {
  if (pathname === AUTH_PATHS.login) return "login";
  return pathname === AUTH_PATHS.register ? "register" : "start";
}

/**
 * The dialog follows the address: opening adds a history entry, a tab replaces
 * it, closing returns to `/`. The view changes before the server answers.
 */
function useStartView() {
  const router = useRouter();
  const current = viewOf(usePathname());
  const [view, setViewAhead] = useOptimistic(current);
  const previous = useRef(current);
  const wasOpenedHere = useRef(false);
  const isClosing = useRef(false);
  useEffect(() => {
    if (current === "start") {
      wasOpenedHere.current = false;
      isClosing.current = false;
    } else if (previous.current === "start") {
      wasOpenedHere.current = true;
    }
    previous.current = current;
  }, [current]);

  const show = (next: StartView, navigate: () => void) => startTransition(() => { setViewAhead(next); navigate(); });
  const open = (tab: AuthTab) => show(tab, () => router.push(AUTH_PATHS[tab], { scroll: false }));
  const switchTab = (tab: AuthTab) => show(tab, () => router.replace(withCurrentQuery(AUTH_PATHS[tab]), { scroll: false }));
  const close = () => {
    if (isClosing.current) return;
    isClosing.current = true;
    // Opened from `/`: going back leaves no second `/` in the history. A deep link has no such entry behind it.
    if (wasOpenedHere.current) router.back();
    else show("start", () => router.replace("/", { scroll: false }));
  };
  return { current, view, open, switchTab, close };
}

export function StartScreen() {
  const { api, queryClient } = useServices();
  const { current, view, open, switchTab, close } = useStartView();
  // Closing a deep-linked dialog must uncover the page already behind it, not a loading state.
  const [isDeepLink] = useState(current !== "start");
  const signInLinkRef = useRef<HTMLAnchorElement>(null);
  // Only `/` asks: `/login` stays a public page that never reads the session.
  const presence = useQuery({ ...sessionPresenceQueryOptions(api, queryClient), enabled: current === "start" });

  const screen = () => {
    if (view === "start" && presence.data === true) return <HomeRedirect />;
    if (view !== "start" || isDeepLink || presence.data === false) {
      return <>
        <StartPage isInert={view !== "start"} onOpen={open} signInLinkRef={signInLinkRef} />
        {view === "start" ? null : <AuthDialog tab={view} onTabChange={switchTab} onClose={close} fallbackFocusRef={signInLinkRef} />}
      </>;
    }
    return <HomeFrame>
      {presence.isError ? <ErrorBlock context="general" error={presence.error} onRetry={() => void presence.refetch()} /> : <LoadingBlock label="Открываем организацию" />}
    </HomeFrame>;
  };
  return <div className="public-surface min-h-dvh bg-canvas text-text-primary">{screen()}</div>;
}
