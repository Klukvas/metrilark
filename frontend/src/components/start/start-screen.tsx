"use client";

import { useQuery } from "@tanstack/react-query";
import { usePathname } from "next/navigation";
import { useEffect, useRef, useState } from "react";

import { AuthDialog, type AuthTab } from "@/components/auth/auth-dialog";
import { HomeFrame, HomeRedirect } from "@/app/home-redirect";
import { AUTH_PATHS, currentAddress } from "@/components/start/start-links";
import { StartPage } from "@/components/start/start-page";
import { ErrorBlock, LoadingBlock } from "@/components/states";
import { useServices } from "@/lib/services";
import { sessionPresenceQueryOptions } from "@/lib/session/session-presence";

type StartView = "start" | AuthTab;

const PAGE_TITLES: Readonly<Record<StartView, string>> = { start: "Metrilark", login: "Вход — Metrilark", register: "Регистрация — Metrilark" };

/** `?next=` must survive a look at the other tab. */
function withCurrentQuery(pathname: string): string {
  return `${pathname}${window.location.search}`;
}

function viewOf(pathname: string): StartView {
  if (pathname === AUTH_PATHS.login) return "login";
  return pathname === AUTH_PATHS.register ? "register" : "start";
}

/**
 * Back to an address with a hash makes Chromium jump to that part of the page
 * and focus it, right after the dialog has closed. The next frame is not drawn
 * yet, so the reader sees neither. Called when the focus is back on the opener.
 */
function keepPlace(scrollY: number) {
  const opener = document.activeElement;
  requestAnimationFrame(() => {
    if (viewOf(window.location.pathname) !== "start") return;
    window.scrollTo(0, scrollY);
    if (opener instanceof HTMLElement) opener.focus({ preventScroll: true });
  });
}

/**
 * The dialog follows the address: opening adds a history entry, a tab replaces
 * it, closing returns to `/`. The three addresses draw one screen, so they
 * change through the History API, which the router follows, without a request:
 * the entry exists before the dialog appears, and Back at any moment closes it.
 */
function useStartView() {
  const view = viewOf(usePathname());
  const previous = useRef(view);
  const wasOpenedHere = useRef(false);
  const isClosing = useRef(false);
  // The page under the dialog: Back may also lead past it, to another part.
  const addressBehind = useRef<string | null>(null);
  const scrollBehind = useRef(0);
  useEffect(() => {
    if (view === "start") {
      if (previous.current !== "start" && currentAddress() === addressBehind.current) keepPlace(scrollBehind.current);
      wasOpenedHere.current = false;
      isClosing.current = false;
    } else if (previous.current === "start") {
      // Forward leads here without `open`.
      wasOpenedHere.current = true;
      scrollBehind.current = window.scrollY;
    }
    previous.current = view;
    // The page's metadata comes from the server, which is not asked here.
    document.title = PAGE_TITLES[view];
  }, [view]);

  const open = (tab: AuthTab) => {
    // The second click of a double click may reach the link before the dialog covers it: one opening is one entry.
    if (viewOf(window.location.pathname) !== "start") return;
    // The dialog may be closed before the screen has seen it open: the marks belong to this opening, not to the last one.
    isClosing.current = false;
    wasOpenedHere.current = true;
    addressBehind.current = currentAddress();
    window.history.pushState(null, "", AUTH_PATHS[tab]);
  };
  const switchTab = (tab: AuthTab) => window.history.replaceState(null, "", withCurrentQuery(AUTH_PATHS[tab]));
  const close = () => {
    if (isClosing.current) return;
    isClosing.current = true;
    // Opened from `/`: going back leaves no second `/` in the history. A deep link has no such entry behind it.
    if (wasOpenedHere.current) window.history.back();
    else window.history.replaceState(null, "", "/");
  };
  return { view, open, switchTab, close };
}

interface StartScreenProps {
  /** The browser sent a session cookie: this is probably a member on the way to the cabinet. */
  readonly hasSessionCookie: boolean;
}

export function StartScreen({ hasSessionCookie }: StartScreenProps) {
  const { api, queryClient } = useServices();
  const { view, open, switchTab, close } = useStartView();
  // Closing a deep-linked dialog must uncover the page already behind it, not a loading state.
  const [isDeepLink] = useState(view !== "start");
  const signInLinkRef = useRef<HTMLAnchorElement>(null);
  // Only `/` asks: `/login` stays a public page that never reads the session.
  const presence = useQuery({ ...sessionPresenceQueryOptions(api, queryClient), enabled: view === "start" });

  const isMember = view === "start" && presence.data === true;
  const isStartPage = !isMember && (view !== "start" || isDeepLink || presence.data === false);
  const screen = () => {
    if (isMember) return <HomeRedirect />;
    if (isStartPage) {
      return <>
        <StartPage isInert={view !== "start"} onOpen={open} signInLinkRef={signInLinkRef} />
        {view === "start" ? null : <AuthDialog tab={view} onTabChange={switchTab} onClose={close} fallbackFocusRef={signInLinkRef} />}
      </>;
    }
    return <HomeFrame>
      {presence.isError ? <ErrorBlock context="general" error={presence.error} onRetry={() => void presence.refetch()} /> : <LoadingBlock label="Открываем организацию" />}
    </HomeFrame>;
  };
  // Until the session answers, only the cookie tells the palettes apart: a member keeps the cabinet's, a visitor gets the start page's from the first paint.
  const isPublic = isStartPage || (!isMember && !hasSessionCookie);
  return <div className={`${isPublic ? "public-surface " : ""}min-h-dvh bg-canvas text-text-primary`}>{screen()}</div>;
}
