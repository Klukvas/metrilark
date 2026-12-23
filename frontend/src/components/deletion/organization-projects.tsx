"use client";

import { PortfolioScreen } from "@/app/o/[org]/projects/portfolio-screen";
import { DeletingProjects } from "@/components/deletion/deleting-projects";
import { OrganizationDeletionGate } from "@/components/deletion/organization-deletion-gate";

/**
 * The projects page of an organization in `deleting.*`: neither the portfolio
 * nor the project list is asked for, the gate says one calm thing instead
 * (see `OrganizationDeletionGate`).
 */
export function OrganizationProjects({
  organizationId,
}: {
  readonly organizationId: string;
}) {
  return (
    <OrganizationDeletionGate
      organizationId={organizationId}
      title="Проекты"
      subject="projects"
      eyebrow="Все проекты организации"
      loadingLabel="Загрузка проектов"
    >
      {/* The portfolio report counts active projects only: projects in deletion are listed apart, under it. */}
      <div className="flex min-w-0 flex-col gap-5">
        <PortfolioScreen organizationId={organizationId} />
        <DeletingProjects organizationId={organizationId} />
      </div>
    </OrganizationDeletionGate>
  );
}
