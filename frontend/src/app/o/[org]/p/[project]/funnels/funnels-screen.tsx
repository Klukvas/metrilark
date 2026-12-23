"use client";

import Link from "next/link";
import { useRef } from "react";

import { primaryButtonClass } from "@/components/controls";
import { DataText } from "@/components/data/data-text";
import { FunnelFrame } from "@/components/funnels/funnel-frame";
import { DataBlock } from "@/components/reports/data-block";
import type { components } from "@/lib/api/schema.gen";
import { windowLabel } from "@/lib/funnels/funnel-draft";
import { funnelHref, newFunnelHref } from "@/lib/funnels/funnel-links";
import { useFunnels } from "@/lib/goals/goal-queries";
import type { ProjectRef } from "@/lib/query/keys";
import { canManage, useOrganizationRole } from "@/lib/session/project-role";
import { PROJECT_DEFAULT_PERIOD, type ReportState } from "@/lib/url/report-state";
import { useReportState } from "@/lib/url/use-report-state";

/**
 * «Воронки» of a project (4-02 S7): the project's funnels, each a link to its
 * report with the screen's period, environment and filters, and «Создать
 * воронку» for an owner or admin. The editor is a page of its own (R6).
 */

type FunnelList = components["schemas"]["FunnelList"];

interface ScreenProps {
  readonly organizationId: string;
  readonly projectId: string;
}

/** «2 шага», «5 шагов»: Russian plural of a step count from 2 to 8. */
const stepsLabel = (count: number): string => `${count} ${count >= 2 && count <= 4 ? "шага" : "шагов"}`;

export function FunnelsScreen({ organizationId, projectId }: ScreenProps) {
  const { state, update } = useReportState({ defaultPeriod: PROJECT_DEFAULT_PERIOD });
  const headingRef = useRef<HTMLHeadingElement>(null);
  return <FunnelFrame organizationId={organizationId} projectId={projectId} state={state} update={update} heading="Воронки" headingRef={headingRef} backHref={null}>
    {() => <ProjectFunnels project={{ organizationId, projectId }} state={state} />}
  </FunnelFrame>;
}

function ProjectFunnels({ project, state }: { readonly project: ProjectRef; readonly state: ReportState }) {
  const funnels = useFunnels(project);
  const isManager = canManage(useOrganizationRole(project.organizationId));
  const render = (list: FunnelList) => <ul className="flex flex-col">
    {list.items.map((funnel) => <li key={funnel.id} className="flex flex-col gap-1 border-t border-border py-3 first:border-t-0">
      <Link href={funnelHref(project, funnel.id, state)} className="self-start font-semibold underline underline-offset-4 [overflow-wrap:anywhere]"><DataText value={funnel.name} /></Link>
      <span className="text-sm text-text-secondary">{stepsLabel(funnel.steps.length)} · окно: {windowLabel(funnel.window).toLowerCase()}</span>
    </li>)}
  </ul>;
  return <section className="report-panel flex flex-col gap-3" aria-labelledby="funnel-list-title">
    <div className="flex flex-wrap items-center justify-between gap-3">
      <h2 id="funnel-list-title" className="report-heading">Воронки проекта</h2>
      {isManager ? <Link href={newFunnelHref(project, state)} className={primaryButtonClass}>Создать воронку</Link> : null}
    </div>
    <p className="text-xs text-text-secondary">Воронка показывает, сколько посетителей прошли шаги по порядку и на каком шаге уходят.</p>
    {isManager ? null : <p className="text-xs text-text-secondary">Воронки создают и меняют владелец и администраторы.</p>}
    <DataBlock query={funnels} loading={{ kind: "portfolio", label: "Загрузка воронок" }} render={render} isEmpty={(list) => list.items.length === 0}
      empty={<p className="text-sm text-text-secondary">Воронок пока нет.</p>} />
  </section>;
}
