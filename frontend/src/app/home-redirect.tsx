"use client";

import { useRouter } from "next/navigation";
import { useEffect, type ReactNode } from "react";

import { ErrorBlock, LoadingBlock } from "@/components/states";
import { useSession } from "@/lib/queries";
import { SessionWatcher } from "@/lib/session/session-watcher";

/** The plain column `/` shows while it is not yet known where to send the person. */
export function HomeFrame({ children }: { readonly children: ReactNode }) {
  return (
    <main className="mx-auto flex max-w-xl flex-col gap-4 p-6">
      <h1 className="text-2xl font-semibold">Metrilark</h1>
      {children}
    </main>
  );
}

/**
 * `/` sends a signed-in user to the first organization they belong to. A
 * session that ends meanwhile is handled by the session watcher (401 → login).
 */
export function HomeRedirect() {
  const router = useRouter();
  const session = useSession();
  const firstOrganization = session.data?.organizations.find((organization) => organization.lifecycle_state === "active") ?? session.data?.organizations[0];

  useEffect(() => {
    if (firstOrganization !== undefined) {
      // Deleting organizations remain reachable so their owner can cancel.
      router.replace(`/o/${firstOrganization.id}/${firstOrganization.lifecycle_state === "active" && firstOrganization.registry_hold === null ? "projects" : "settings"}`);
    } else if (session.data !== undefined) {
      router.replace("/organizations/new");
    }
  }, [firstOrganization, session.data, router]);

  return (
    <HomeFrame>
      <SessionWatcher />
      {session.isPending || firstOrganization !== undefined ? <LoadingBlock label="Открываем организацию" /> : null}
      {session.isError ? <ErrorBlock context="general" error={session.error} onRetry={() => void session.refetch()} /> : null}
      {session.data !== undefined && firstOrganization === undefined ? (
        <a href="/organizations/new" className="min-h-11 text-sm underline">Создать первую организацию</a>
      ) : null}
    </HomeFrame>
  );
}
