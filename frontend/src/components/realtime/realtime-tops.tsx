import type { ReactNode } from "react";

import { DataText } from "@/components/data/data-text";
import { SourceIcon } from "@/components/reports/source-icon";
import type { RealtimeReport } from "@/lib/reports/realtime-format";
import { DIRECT_SOURCE_LABEL } from "@/lib/reports/source-icons";

/**
 * Top-10 pages and sources of the window (4-13 S6). Paths and source names
 * come from ingestion, so they are data text only; a visit without a
 * referrer is «Прямые заходы», as in the `referrer_source` breakdown.
 */

type Row = { readonly key: string; readonly label: ReactNode; readonly pageviews: number };

function TopList({ title, rows }: { readonly title: string; readonly rows: readonly Row[] }) {
  return <section className="flex min-w-0 flex-col gap-2">
    <h3 className="text-base font-semibold">{title}</h3>
    {rows.length === 0 ? <p className="text-sm text-text-secondary">Просмотров за эти 30 минут нет.</p>
      : <ol className="flex flex-col text-sm">{rows.map((row) => <li key={row.key} className="flex items-center justify-between gap-3 border-b border-border py-2 last:border-b-0">
        <span className="flex min-w-0 items-center gap-2 [overflow-wrap:anywhere]">{row.label}</span>
        <span className="tabular-nums">{row.pageviews}</span>
      </li>)}</ol>}
  </section>;
}

export function RealtimeTops({ report }: { readonly report: RealtimeReport }) {
  const pages: Row[] = report.pages.map((page) => ({ key: page.path, label: <DataText value={page.path} />, pageviews: page.pageviews }));
  const sources: Row[] = report.sources.map((source) => ({
    key: source.referrer_source ?? "\u0000direct",
    label: <><SourceIcon source={source.referrer_source} decorative />{source.referrer_source === null ? <span className="text-text-secondary">{DIRECT_SOURCE_LABEL}</span> : <DataText value={source.referrer_source} />}</>,
    pageviews: source.pageviews,
  }));
  return <div className="grid gap-6 md:grid-cols-2">
    <TopList title="Страницы" rows={pages} />
    <TopList title="Источники" rows={sources} />
  </div>;
}
