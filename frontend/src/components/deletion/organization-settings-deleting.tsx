"use client";

import { DeletionPanel } from "@/components/deletion/deletion-panel";
import { panelClass } from "@/components/management/ui";

/**
 * The organization settings while the organization is being deleted: only the
 * deletion panel, where the cancel lives. The rest of the page (name, audit
 * link) reads data the API refuses in every `deleting.*` state.
 */
export function OrganizationSettingsDeleting({ organizationId }: { readonly organizationId: string }) {
  return (
    <div className="space-y-6">
      <h1 className="text-2xl font-semibold">Настройки организации</h1>
      <section className={panelClass}>
        <h2 className="text-lg font-semibold">Организация удаляется</h2>
        <DeletionPanel target={{ type: "organization", organizationId }} />
      </section>
    </div>
  );
}
