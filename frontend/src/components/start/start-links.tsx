"use client";

import Link from "next/link";
import type { ReactNode, RefObject } from "react";

import type { AuthTab } from "@/components/auth/auth-dialog";

export const AUTH_PATHS: Readonly<Record<AuthTab, string>> = { login: "/login", register: "/register" };

export const currentAddress = () => `${window.location.pathname}${window.location.search}${window.location.hash}`;

/** The parts of the start page the header and the footer point at, in page order. */
export const START_SECTIONS = [
  { id: "reports", label: "Отчёты" },
  { id: "funnels", label: "Цели и воронки" },
  { id: "events", label: "События" },
  { id: "connect", label: "Подключение" },
  { id: "privacy", label: "Приватность" },
] as const;

export type StartSectionId = (typeof START_SECTIONS)[number]["id"];

interface AuthLinkProps {
  readonly tab: AuthTab;
  readonly onOpen: (tab: AuthTab) => void;
  readonly className: string;
  readonly children: ReactNode;
  readonly ref?: RefObject<HTMLAnchorElement | null>;
}

/** A real link, so opening in a new tab works; a plain click opens the dialog at once. */
export function AuthLink({ tab, onOpen, className, children, ref }: AuthLinkProps) {
  return <Link href={AUTH_PATHS[tab]} prefetch={false} scroll={false} ref={ref} className={className}
    // Safari leaves a clicked link without the focus, and the dialog returns the focus to where it was.
    onClick={(event) => { event.currentTarget.focus({ preventScroll: true }); }}
    onNavigate={(event) => { event.preventDefault(); onOpen(tab); }}>{children}</Link>;
}

/** Shows a part of the page and gives its heading the focus, so the next Tab continues from there. */
export function showSection(id: string) {
  const target = document.getElementById(id);
  target?.scrollIntoView();
  target?.focus({ preventScroll: true });
}

/**
 * The address changes through the History API, like the dialog's. The router's
 * own navigation does not scroll to the section the address already names and,
 * on a page loaded with a hash, adds the new hash to the old one. A plain `#`
 * link would leave a history entry without the router's state, and Back from
 * the dialog to it would not close the dialog.
 */
function goToSection(id: StartSectionId) {
  const address = `/#${id}`;
  if (currentAddress() !== address) window.history.pushState(null, "", address);
  showSection(id);
}

/** A real link to a part of the page; a plain click stays on the page. */
export function SectionLink({ id, className, children }: { readonly id: StartSectionId; readonly className: string; readonly children: ReactNode }) {
  return <Link href={`/#${id}`} prefetch={false} className={className}
    onNavigate={(event) => { event.preventDefault(); goToSection(id); }}>{children}</Link>;
}
