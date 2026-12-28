"use client";

import Link from "next/link";
import type { ReactNode, RefObject } from "react";

import type { AuthTab } from "@/components/auth/auth-dialog";

export const AUTH_PATHS: Readonly<Record<AuthTab, string>> = { login: "/login", register: "/register" };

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
    onNavigate={(event) => { event.preventDefault(); onOpen(tab); }}>{children}</Link>;
}

/**
 * A link to a part of the page. It goes through the router: the history entry
 * of a plain `#` link lacks the router's state, so Back from the dialog to it
 * would leave the dialog open. The heading takes the focus, as it would from a
 * plain link, so the next Tab continues from there.
 */
export function SectionLink({ id, className, children }: { readonly id: StartSectionId; readonly className: string; readonly children: ReactNode }) {
  return <Link href={`/#${id}`} prefetch={false} className={className}
    onNavigate={() => document.getElementById(id)?.focus({ preventScroll: true })}>{children}</Link>;
}
