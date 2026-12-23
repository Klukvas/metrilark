"use client";

import Link from "next/link";

import { DataText } from "@/components/data/data-text";
import { DataBlock } from "@/components/reports/data-block";
import { usePropertyKeys, type PropertyKeyList } from "@/lib/settings/settings-queries";
import type { ProjectScope } from "@/lib/query/keys";
import { parseFilterExpression } from "@/lib/reports/filter-groups";
import { PROJECT_DEFAULT_PERIOD, serializeReportState, type ReportState } from "@/lib/url/report-state";

/**
 * The project's property keys beside its events (4-02 S5): one list for the
 * environment, not per event — the API has no keys of a single event. A key's
 * values are strings from ingestion, so this panel never shows them: «Значения»
 * opens the detailed report `prop:<key>` of 4-01 with the screen's context,
 * the event's `name:is:` filter included when one is chosen (R8). A failed
 * registry fails only this panel.
 */

type PropertyKeyInfo = PropertyKeyList["items"][number];

export const PROPERTY_STATUS_LABELS: Readonly<Record<PropertyKeyInfo["status"], string>> = {
  allowed: "Разрешён",
  pending_approval: "Ждёт одобрения",
  denied: "Запрещён",
  auto_denied: "Запрещён автоматически: в проекте больше 100 ключей",
  excluded: "Исключён из отчётов: больше 100 000 значений в сутки",
  deleted: "Данные ключа удалены",
};

/** Only an allowed key that is not an identifier has a report of its values. */
const hasValueReport = (item: PropertyKeyInfo): boolean => item.status === "allowed" && !item.flags.probable_identifier;

function flagsText(item: PropertyKeyInfo): string | null {
  if (item.flags.probable_identifier) return "Похож на идентификатор: отчёта по значениям нет";
  return item.flags.high_cardinality ? "Много разных значений" : null;
}

/** The events the screen's filters choose with `name:is:`. */
function chosenEvents(filters: readonly string[]): readonly string[] {
  return filters.map(parseFilterExpression).flatMap((filter) => (filter !== null && filter.dimension === "name" && filter.op === "is" ? [filter.value] : []));
}

interface PanelProps {
  readonly scope: ProjectScope;
  readonly state: ReportState;
}

function KeyRow({ item, href }: { readonly item: PropertyKeyInfo; readonly href: string }) {
  const flags = flagsText(item);
  return <li className="flex flex-wrap items-baseline justify-between gap-x-4 gap-y-1 border-t border-border py-2 first:border-t-0">
    <div className="flex min-w-0 flex-col">
      <DataText value={item.key} className="font-mono text-sm [overflow-wrap:anywhere]" />
      <span className="text-xs text-text-secondary">{PROPERTY_STATUS_LABELS[item.status]}</span>
      {flags === null ? null : <span className="text-xs text-text-secondary">{flags}</span>}
    </div>
    {hasValueReport(item)
      ? <Link href={href} className="inline-flex min-h-11 items-center text-sm underline underline-offset-4">Значения{" "}<span className="sr-only">свойства <DataText value={item.key} /></span></Link>
      : null}
  </li>;
}

function ChosenEvents({ names }: { readonly names: readonly string[] }) {
  if (names.length === 0) return null;
  return <p className="text-xs text-text-secondary">
    Значения откроются {names.length === 1 ? "для события" : "для событий"} {names.map((name, index) => <span key={name}>{index === 0 ? "" : ", "}«<DataText value={name} />»</span>)}.
  </p>;
}

export function AllowedProperties({ scope, state }: PanelProps) {
  const query = usePropertyKeys(scope);
  const context = serializeReportState(state, { defaultPeriod: PROJECT_DEFAULT_PERIOD }).toString();
  const hrefOf = (key: string) => {
    const path = `/o/${scope.organizationId}/p/${scope.projectId}/reports/${encodeURIComponent(`prop:${key}`)}`;
    return context === "" ? path : `${path}?${context}`;
  };
  const render = (list: PropertyKeyList) => <div className="flex flex-col gap-2">
    {list.over_project_limit ? <p className="text-sm">В проекте больше 100 ключей: новые ключи запрещаются автоматически.</p> : null}
    <ul className="flex flex-col">{list.items.map((item) => <KeyRow key={item.key} item={item} href={hrefOf(item.key)} />)}</ul>
  </div>;
  return <section className="report-panel flex flex-col gap-3" aria-labelledby="event-properties-title">
    <h2 id="event-properties-title" className="report-heading">Свойства событий</h2>
    <p className="text-xs text-text-secondary">Общий список ключей проекта в этой среде, а не свойства отдельного события. Значения свойств открываются в отчёте по ключу.</p>
    <ChosenEvents names={chosenEvents(state.filters)} />
    <DataBlock query={query} loading={{ kind: "portfolio", label: "Загрузка свойств" }} render={render} isEmpty={(list) => list.items.length === 0}
      empty={<p className="text-sm text-text-secondary">В этой среде ещё нет ключей свойств.</p>} />
  </section>;
}
