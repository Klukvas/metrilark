"use client";

import Link from "next/link";
import { useId, useRef, useState, type KeyboardEvent } from "react";

import { BreakdownTable } from "@/components/reports/breakdown-table";
import { ReportBlock, type ReportBlockProps } from "@/components/reports/report-block";
import type { ProjectScope } from "@/lib/query/keys";
import { useReport, type ReportParams } from "@/lib/reports/report-queries";
import type { Report } from "@/lib/reports/types";

/**
 * A compact report of the overview (plan, «Основной экран аналитики»): a few
 * dimensions behind tabs, of which only the active one is requested, with its
 * top values (D14). A click on a value adds its filter; «Все» opens the
 * detailed report of the tab's dimension in the same context.
 */

/** Values per card (D14). */
export const CARD_LIMIT = 10;

export interface ReportCardTab {
  readonly dimension: string;
  readonly label: string;
}

export interface ReportCardProps {
  readonly title: string;
  readonly tabs: readonly [ReportCardTab, ...ReportCardTab[]];
  readonly scope: ProjectScope;
  readonly params: ReportParams;
  readonly compare: boolean;
  readonly onFilter: (expression: string) => void;
  /** The detailed report of a dimension with the current context. */
  readonly detailHref: (dimension: string) => string;
  readonly onResetFilters: () => void;
  readonly onShowPeriod: NonNullable<ReportBlockProps["onShowPeriod"]>;
}

/** Arrow keys, Home and End move between tabs and select the one they reach (WAI-ARIA tabs, automatic activation). */
function nextTabIndex(key: string, current: number, count: number): number | null {
  switch (key) {
    case "ArrowRight": return (current + 1) % count;
    case "ArrowLeft": return (current - 1 + count) % count;
    case "Home": return 0;
    case "End": return count - 1;
    default: return null;
  }
}

function CardBody({ tab, scope, params, compare, onFilter, onResetFilters, onShowPeriod }: Omit<ReportCardProps, "title" | "tabs" | "detailHref"> & { readonly tab: ReportCardTab }) {
  const query = useReport(scope, { operation: "breakdown", params: { ...params, dimension: tab.dimension, limit: CARD_LIMIT } });
  const render = (report: Report) => report.data.breakdown === undefined ? null
    : <BreakdownTable breakdown={report.data.breakdown} compare={compare} onFilter={onFilter} compact />;
  return <ReportBlock query={query} loading={{ kind: "portfolio", label: `Загрузка: ${tab.label}` }} render={render}
    filters={params.filters} onResetFilters={onResetFilters} onShowPeriod={onShowPeriod} />;
}

export function ReportCard({ title, tabs, detailHref, ...body }: ReportCardProps) {
  const baseId = useId();
  const [activeIndex, setActiveIndex] = useState(0);
  const tabRefs = useRef<(HTMLButtonElement | null)[]>([]);
  const active = tabs[activeIndex] ?? tabs[0];
  const tabId = (index: number) => `${baseId}-tab-${index}`;
  const panelId = `${baseId}-panel`;
  const onKeyDown = (event: KeyboardEvent<HTMLDivElement>) => {
    const next = nextTabIndex(event.key, activeIndex, tabs.length);
    if (next === null) return;
    event.preventDefault();
    setActiveIndex(next);
    tabRefs.current[next]?.focus();
  };
  return <section className="report-panel flex min-w-0 flex-col gap-3" aria-labelledby={`${baseId}-title`}>
    <div className="flex flex-wrap items-baseline justify-between gap-2">
      <h2 id={`${baseId}-title`} className="report-heading">{title}</h2>
      <Link href={detailHref(active.dimension)} aria-label={`Все — ${active.label}`} className="inline-flex min-h-11 items-center text-sm underline underline-offset-4">Все</Link>
    </div>
    {tabs.length > 1 ? <div role="tablist" aria-label={title} onKeyDown={onKeyDown} className="flex flex-wrap gap-2">
      {tabs.map((tab, index) => {
        const isActive = index === activeIndex;
        return <button key={tab.dimension} ref={(node) => { tabRefs.current[index] = node; }} type="button" role="tab" id={tabId(index)}
          aria-selected={isActive} aria-controls={panelId} tabIndex={isActive ? 0 : -1} onClick={() => setActiveIndex(index)}
          className={`min-h-11 rounded-control border px-3 text-sm ${isActive ? "border-selected-indicator bg-selected font-semibold text-on-selected" : "border-control-border bg-surface hover:bg-surface-raised"}`}>{tab.label}</button>;
      })}
    </div> : null}
    <div id={panelId} role={tabs.length > 1 ? "tabpanel" : undefined} aria-labelledby={tabs.length > 1 ? tabId(activeIndex) : undefined} className="min-w-0">
      {/* A new tab is a new block: the previous tab's rows are never shown under its name. */}
      <CardBody key={active.dimension} tab={active} {...body} />
    </div>
  </section>;
}
