import { useId } from "react";

import { DataText } from "@/components/data/data-text";
import { ScrollRegion } from "@/components/data/scroll-region";
import type { components } from "@/lib/api/schema.gen";
import { formatCount } from "@/lib/billing/billing-format";

type ProjectUsage = components["schemas"]["Usage"]["by_project"][number];

const COLUMNS = [["accepted", "Принято"], ["billable", "Тарифицируется"], ["staging", "Staging"], ["diagnostic", "Диагностика"]] as const;

/**
 * Usage by project; a deleted project keeps its row without a name (OpenAPI
 * `by_project.name`). A narrow screen scrolls the table inside a named region
 * the keyboard reaches, as the report tables do (QA 4-05 m4).
 */
export function UsageProjects({ projects }: { readonly projects: readonly ProjectUsage[] }) {
  const titleId = useId();
  return <section className="report-panel" aria-labelledby={titleId}>
    <h2 id={titleId} className="report-heading">По проектам</h2>
    {projects.length === 0 ? <p className="text-sm text-text-secondary">В этом окне у проектов нет событий.</p> : <ScrollRegion label="По проектам" hint>
      <table className="w-full min-w-[34rem] text-sm">
        <thead><tr className="text-left text-xs text-text-secondary">
          <th scope="col" className="py-2 pr-4 font-normal">Проект</th>
          {COLUMNS.map(([key, label]) => <th key={key} scope="col" className="py-2 pr-4 text-right font-normal">{label}</th>)}
        </tr></thead>
        <tbody>{projects.map((project) => <tr key={project.project_id} className="border-t border-border">
          <th scope="row" className="py-2 pr-4 text-left font-normal">{project.deleted || project.name === null ? <span className="text-text-secondary">Удалённый проект</span> : <DataText value={project.name} />}</th>
          {COLUMNS.map(([key]) => <td key={key} className="py-2 pr-4 text-right tabular-nums">{formatCount(project.counts[key])}</td>)}
        </tr>)}</tbody>
      </table>
    </ScrollRegion>}
  </section>;
}
