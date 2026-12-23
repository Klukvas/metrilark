"use client";

import { useState } from "react";

import { ExportForm } from "@/components/exports/export-form";
import { ExportList } from "@/components/exports/export-list";
import type { ExportRequest } from "@/lib/exports/export-queries";
import { ProjectServiceFrame } from "@/components/settings/project-service-frame";
import { EXPORTS_TITLE } from "@/lib/settings/settings-routes";
import { useNow } from "@/lib/time/use-now";
import { resolvePeriod } from "@/lib/url/period";

/**
 * «Экспорт» (4-13 S7): the form starts from the report context the user came
 * with — the period counted in the project's timezone and the filters — and
 * the list is the organization's, every project's jobs together (R3).
 */
export function ExportsScreen({ organizationId, projectId }: { readonly organizationId: string; readonly projectId: string }) {
  const now = useNow();
  const [repeated, setRepeated] = useState<{ readonly request: ExportRequest; readonly needsChange: boolean; readonly count: number } | null>(null);
  const repeat = (request: ExportRequest, needsChange: boolean) => {
    setRepeated((current) => ({ request, needsChange, count: (current?.count ?? 0) + 1 }));
    // The form is above the list: bring the first field into view and put the keyboard there.
    requestAnimationFrame(() => {
      const field = document.getElementById("export-from");
      field?.scrollIntoView({ block: "center" });
      field?.focus();
    });
  };
  return <ProjectServiceFrame organizationId={organizationId} projectId={projectId} title={EXPORTS_TITLE} hasTabs>
    {({ scope, project, state }) => <>
      <ExportForm key={`${scope.environment}:${repeated?.count ?? 0}`} prefill={repeated === null ? undefined : { request: repeated.request, needsChange: repeated.needsChange }} scope={scope} timezone={project.timezone}
        initialRange={resolvePeriod(state.period, project.timezone, new Date(now))} initialFilters={state.filters} />
      <ExportList organizationId={organizationId} repeat={{ projectId, environment: scope.environment, onRepeat: repeat }} />
    </>}
  </ProjectServiceFrame>;
}
