"use client";

import { useRouter } from "next/navigation";
import { useRef } from "react";

import { FunnelEditor } from "@/components/funnels/funnel-editor";
import { FunnelFrame } from "@/components/funnels/funnel-frame";
import { funnelHref, funnelListHref } from "@/lib/funnels/funnel-links";
import { useEventNames, useGoals } from "@/lib/goals/goal-queries";
import type { ProjectRef } from "@/lib/query/keys";
import { canManage, useOrganizationRole } from "@/lib/session/project-role";
import { PROJECT_DEFAULT_PERIOD } from "@/lib/url/report-state";
import { useReportState } from "@/lib/url/use-report-state";

/**
 * «Новая воронка» (4-02 S7, R6): the editor on a page of its own, so Back
 * leaves it. A created funnel opens its report with the same report context;
 * «Отмена» returns to the list. A viewer is told who creates funnels.
 */

interface ScreenProps {
  readonly organizationId: string;
  readonly projectId: string;
}

export function NewFunnelScreen({ organizationId, projectId }: ScreenProps) {
  const { state, update } = useReportState({ defaultPeriod: PROJECT_DEFAULT_PERIOD });
  const headingRef = useRef<HTMLHeadingElement>(null);
  const project: ProjectRef = { organizationId, projectId };
  return <FunnelFrame organizationId={organizationId} projectId={projectId} state={state} update={update} heading="Новая воронка" headingRef={headingRef}
    backHref={funnelListHref(project, state)}>
    {() => <NewFunnel project={project} listHref={funnelListHref(project, state)} hrefOf={(funnelId) => funnelHref(project, funnelId, state)} />}
  </FunnelFrame>;
}

function NewFunnel({ project, listHref, hrefOf }: { readonly project: ProjectRef; readonly listHref: string; readonly hrefOf: (funnelId: string) => string }) {
  const router = useRouter();
  const role = useOrganizationRole(project.organizationId);
  const goals = useGoals(project);
  const eventNames = useEventNames(project);
  // The role arrives with the organizations; until then neither the editor nor the refusal shows.
  if (role === null) return null;
  if (!canManage(role)) return <p className="report-panel text-sm">Воронки создают владелец и администраторы.</p>;
  return <FunnelEditor project={project} target={null} goals={goals.data?.items ?? []} eventNames={eventNames.data?.items ?? []}
    onSaved={(funnel) => router.push(hrefOf(funnel.id))} onCancel={() => router.push(listHref)} />;
}
