"use client";

import { ConnectionStatus } from "@/components/integration/connection-status";
import { DiagnosticCheck } from "@/components/integration/diagnostic-check";
import { InstallSteps } from "@/components/integration/install-steps";
import { IntegrationWarnings } from "@/components/integration/integration-warnings";
import { LifecycleGate } from "@/components/reports/lifecycle-gate";
import { ContextBar } from "@/components/shell/context-bar";
import { ErrorBlock } from "@/components/states";
import type { IngestOrigin } from "@/lib/integration/ingest-origin";
import { useEnvironments, useProjectDomains } from "@/lib/integration/integration-queries";
import type { Stack } from "@/lib/integration/snippets";
import { useDiagnostics, useProjects } from "@/lib/queries";
import type { ProjectScope } from "@/lib/query/keys";
import type { Schemas } from "@/lib/reports/types";
import { canManage, useOrganizationRole } from "@/lib/session/project-role";
import { useReportState } from "@/lib/url/use-report-state";

/**
 * The connection screen (4-03 S7; plan, «Подключение и диагностика»): the
 * environment in the context bar, then warnings, the connection status, the
 * install steps «стек → инструкция» and the diagnostic check. Each block reads
 * on its own, so a failed one hides nothing else. The diagnostics are asked
 * once here and shared: a second `useDiagnostics` would poll twice. A new
 * project or environment remounts the body, so the status, the polling window
 * and a shown server token of the previous scope are gone at once.
 */

interface IntegrationScreenProps {
  readonly organizationId: string;
  readonly projectId: string;
  /** Null when `METRILARK_INGEST_ORIGIN` is not configured: only the snippets are unavailable. */
  readonly ingestOrigin: IngestOrigin | null;
}

export function IntegrationScreen({ organizationId, projectId, ingestOrigin }: IntegrationScreenProps) {
  const { state, stack, update } = useReportState({ hasStack: true });
  const projects = useProjects(organizationId);
  const project = projects.data?.items.find((item) => item.id === projectId);
  const isProjectMissing = projects.isSuccess && project === undefined;
  const scope: ProjectScope = { organizationId, projectId, environment: state.environment };
  return <div className="flex min-w-0 flex-col gap-5">
    <LifecycleGate organizationId={organizationId} projectId={projectId}>
      <ContextBar organizationId={organizationId} projectId={projectId} timezone={project?.timezone ?? null} state={state} onChange={update}
        hasPeriod={false} hasCompare={false} />
      <div><p className="mb-1 break-words text-xs text-text-secondary">{project?.name}</p><h1 className="text-2xl font-semibold">Подключение и диагностика</h1></div>
      {projects.isError ? <ErrorBlock error={projects.error} onRetry={() => void projects.refetch()} /> : null}
      {isProjectMissing ? <p role="alert" className="report-panel text-danger">Проект не найден в этой организации.</p> : null}
      {projects.isError || isProjectMissing ? null
        : <IntegrationBody key={`${organizationId}/${projectId}/${state.environment}`} scope={scope} project={project} stack={stack}
          onStackChange={(next) => update(state, { stack: next })} ingestOrigin={ingestOrigin} />}
    </LifecycleGate>
  </div>;
}

interface IntegrationBodyProps {
  readonly scope: ProjectScope;
  readonly project: Schemas["Project"] | undefined;
  readonly stack: Stack;
  readonly onStackChange: (stack: Stack) => void;
  readonly ingestOrigin: IngestOrigin | null;
}

function IntegrationBody({ scope, project, stack, onStackChange, ingestOrigin }: IntegrationBodyProps) {
  const diagnostics = useDiagnostics(scope, project !== undefined);
  const environments = useEnvironments(scope);
  const domains = useProjectDomains(scope);
  const isManager = canManage(useOrganizationRole(scope.organizationId));
  const timezone = project?.timezone ?? "Etc/UTC";
  const environment = environments.data?.items.find((item) => item.name === scope.environment);
  return <>
    <IntegrationWarnings project={scope} environment={environment} domains={domains.data} sdkVersions={diagnostics.query.data?.sdk_versions ?? []} timezone={timezone} />
    <ConnectionStatus query={diagnostics.query} polling={diagnostics.polling} timezone={timezone} />
    <InstallSteps scope={scope} stack={stack} onStackChange={onStackChange} ingestOrigin={ingestOrigin} canManage={isManager} />
    <DiagnosticCheck scope={scope} canManage={isManager} domains={domains.data} onRetryDomains={domains.isError ? () => void domains.refetch() : undefined}
      diagnostics={diagnostics.query.data} timezone={timezone} ingestOrigin={ingestOrigin} />
  </>;
}
