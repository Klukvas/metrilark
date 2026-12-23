"use client";

import Link from "next/link";

import type { ReactNode } from "react";

import { AppShell } from "@/components/shell/app-shell";
import { ThemeSwitcher } from "@/components/shell/theme-switcher";
import { ErrorBlock, LoadingBlock } from "@/components/states";
import { useSession } from "@/lib/queries";
import { SessionWatcher } from "@/lib/session/session-watcher";
import type { Theme } from "@/lib/theme/theme";

export function AccountShell({ theme, children }: { readonly theme: Theme; readonly children: ReactNode }) {
  const session = useSession();
  if (session.isPending) return <main className="mx-auto max-w-3xl p-6"><LoadingBlock label="Загружаем аккаунт" /></main>;
  if (session.data === undefined) return <main className="mx-auto max-w-3xl p-6"><ErrorBlock context="general" error={session.error} onRetry={() => void session.refetch()} /></main>;
  const organization = session.data.organizations[0];
  if (organization !== undefined) return <AppShell organizationId={organization.id} theme={theme}>{children}</AppShell>;
  return <>
    <SessionWatcher />
    <header className="flex flex-wrap items-center justify-between gap-4 border-b border-border bg-surface px-4 py-3">
      <Link prefetch={false} href="/" className="min-h-11 py-3 font-semibold">Metrilark</Link>
      <ThemeSwitcher initial={theme} />
    </header>
    <main id="content" className="mx-auto max-w-4xl p-4 md:p-6">{children}</main>
  </>;
}
