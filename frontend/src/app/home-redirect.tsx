"use client";

import { useRouter } from "next/navigation";
import { useEffect } from "react";

import { ErrorBlock, LoadingBlock } from "@/components/states";
import { useSession } from "@/lib/queries";
import { SessionWatcher } from "@/lib/session/session-watcher";

/**
 * `/` sends the user to the first organization they belong to. A missing
 * session is handled by the session watcher (401 → login).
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
    <main className="mx-auto flex max-w-xl flex-col gap-4 p-6">
      <SessionWatcher />
      <h1 className="text-2xl font-semibold">Metrilark</h1>
      {session.isPending || firstOrganization !== undefined ? <LoadingBlock label="Открываем организацию" /> : null}
      {session.isError ? <ErrorBlock context="general" error={session.error} onRetry={() => void session.refetch()} /> : null}
      {session.data !== undefined && firstOrganization === undefined ? (
        <a href="/organizations/new" className="min-h-11 text-sm underline">Создать первую организацию</a>
      ) : null}
    </main>
  );
}
