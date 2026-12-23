"use client";

import type { ReactNode } from "react";

import { BlockErrors, type BlockErrorsProps } from "@/components/reports/block-errors";
import { DataBlock, type DataBlockProps, type DataQuery } from "@/components/reports/data-block";
import { staleMarkerText } from "@/lib/reports/freshness";
import { isEmptyReport } from "@/lib/reports/report-emptiness";
import type { Report } from "@/lib/reports/types";

/**
 * One report block in every shared state of stage-4-screens.md («Общие состояния»):
 * `DataBlock` over a `ReportEnvelope`. A report generated over 120 s after its
 * watermark carries «Данные устарели», and each block listed in `errors[]` gets
 * its own notice and retry under the data («Частичная ошибка»).
 */

/** What the block reads from `useQuery<Report>`; a `UseQueryResult<Report>` fits as is. */
export type ReportQuery = DataQuery<Report>;

export interface ReportBlockProps {
  readonly query: ReportQuery;
  /** The steady skeleton and its accessible name, e.g. «Загрузка показателей». */
  readonly loading: DataBlockProps<Report>["loading"];
  readonly render: (report: Report) => ReactNode;
  /** What the answer says about itself (period, freshness), shown above the data and above «Пусто» alike. */
  readonly meta?: (report: Report) => ReactNode;
  /** Defaults to `isEmptyReport`; goals and funnels pass their own. */
  readonly isEmpty?: (report: Report) => boolean;
  /** The request's filters as in the URL: «Нет результатов» instead of «Пусто», and the chip of a refused filter. */
  readonly filters?: readonly string[];
  readonly onResetFilters?: () => void;
  readonly onShowPeriod?: DataBlockProps<Report>["onShowPeriod"];
  readonly blockLabels?: BlockErrorsProps["labels"];
  readonly countsTowardEmptyScreen?: boolean;
}

export function ReportBlock({ query, blockLabels, isEmpty = isEmptyReport, ...props }: ReportBlockProps) {
  const footer = (report: Report) => <BlockErrors report={report} onRetry={() => void query.refetch()} isRetrying={query.isFetching} {...(blockLabels ? { labels: blockLabels } : {})} />;
  return <DataBlock query={query} isEmpty={isEmpty} staleText={staleMarkerText} footer={footer} {...props} />;
}
