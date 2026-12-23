"use client";

import { useRef, useState } from "react";

import { programmaticFocusRingClass } from "@/components/controls";
import { DataText } from "@/components/data/data-text";
import { ExportDownload } from "@/components/exports/export-download";
import { ExportStatus } from "@/components/exports/export-status";
import { panelClass, secondaryButtonClass } from "@/components/management/ui";
import { DataBlock } from "@/components/reports/data-block";
import { MorePagesButton } from "@/components/reports/more-pages-button";
import { useExportJob, useExports, type ExportJob, type ExportRequest } from "@/lib/exports/export-queries";
import { DELETED_PROJECT_LABEL, EXPORT_DATASET_LABELS, exportDateTime, exportPeriod, isDownloadable } from "@/lib/exports/export-texts";
import { useProjects } from "@/lib/queries";
import { firstPagesQuery } from "@/lib/reports/first-pages-query";
import { useNow } from "@/lib/time/use-now";

/**
 * The user's own export jobs (4-13 S3, R3): `listExports` answers «Мои
 * задания» across the organization's projects, so the list shows a project
 * column instead of filtering one project on the client, which would break the
 * cursor. Jobs of other members are not in it, and the heading says so. Newest first, «Показать ещё» by `next_cursor`. A job still queued
 * or running is followed by its own `getExport` poll; a settled one is not.
 */

const ENVIRONMENT_LABELS = { production: "Production", staging: "Staging" } as const;

function ProjectName({ organizationId, projectId }: { readonly organizationId: string; readonly projectId: string }) {
  const projects = useProjects(organizationId);
  if (projects.data === undefined) return <span className="text-text-secondary">Проект</span>;
  const project = projects.data.items.find((item) => item.id === projectId);
  return project === undefined ? <span className="text-text-secondary">{DELETED_PROJECT_LABEL}</span> : <DataText value={project.name} />;
}

const LOADING = { kind: "diagnostics", label: "Загрузка экспортов" } as const;
const EMPTY_TEXT = "У вас пока нет экспортов. Запустите первый в форме выше.";

const isRunning = (job: ExportJob) => job.state === "queued" || job.state === "running";

/** What a job's own project and environment must match for «Повторить»: the form below works in one project and one environment. */
export interface ExportRepeat {
  readonly projectId: string;
  readonly environment: ExportJob["request"]["environment"];
  readonly onRepeat: (request: ExportRequest, needsChange: boolean) => void;
}

function ExportRow({ organizationId, job, repeat }: { readonly organizationId: string; readonly job: ExportJob; readonly repeat?: ExportRepeat | undefined }) {
  const live = useExportJob(organizationId, isRunning(job) ? job.id : null);
  const [fresh, setFresh] = useState<ExportJob | null>(null);
  const [isFocusMoved, setIsFocusMoved] = useState(false);
  const current = fresh ?? live.data ?? job;
  const now = useNow();
  const statusRef = useRef<HTMLDivElement>(null);
  const { request } = current;
  const showFresh = (next: ExportJob) => {
    setFresh(next);
    // «Скачать» disappears with a file that is gone: focus goes to the row's status, not to the page's start.
    if (!isDownloadable(next, Date.now())) {
      setIsFocusMoved(true);
      requestAnimationFrame(() => statusRef.current?.focus());
    }
  };
  // A repeat cannot succeed for too_large (same size) or property_deleted (same missing key): those offer to change the parameters instead.
  const needsChange = current.error_code === "too_large" || current.error_code === "property_deleted";
  const isGone = current.state === "failed" || current.state === "expired" || (current.state === "ready" && !isDownloadable(current, now));
  const repeatLabel = needsChange ? "Изменить параметры и запустить" : "Повторить с теми же параметрами";
  const hasNoOneToRepeat = current.error_code === "account_deleted";
  const isRepeatable = repeat !== undefined && isGone && !hasNoOneToRepeat && repeat.projectId === current.project_id && repeat.environment === request.environment;
  return <li className="grid gap-3 border-b border-border py-4 last:border-b-0 md:grid-cols-[minmax(0,2fr)_minmax(0,2fr)_minmax(0,1fr)]">
    <div className="flex min-w-0 flex-col gap-1 text-sm">
      <span className="font-semibold [overflow-wrap:anywhere]"><ProjectName organizationId={organizationId} projectId={current.project_id} /></span>
      <span className="text-text-secondary">Создан {exportDateTime(current.created_at)}</span>
      <span>{exportPeriod(request.from, request.to)}, {ENVIRONMENT_LABELS[request.environment]}</span>
      <span className="text-text-secondary">{request.datasets.map((dataset) => EXPORT_DATASET_LABELS[dataset]).join(", ")}{request.filters !== undefined && request.filters.length > 0 ? ` · фильтров: ${request.filters.length}` : ""}</span>
    </div>
    <div ref={statusRef} tabIndex={-1} className={`min-w-0 ${programmaticFocusRingClass} focus:outline-offset-4`}><ExportStatus job={current} now={now} isAnnounced={!isFocusMoved} /></div>
    {isDownloadable(current, now) ? <ExportDownload organizationId={organizationId} job={current} onFresh={showFresh} />
      : isRepeatable ? <button type="button" className={`${secondaryButtonClass} self-start justify-self-start`} aria-label={`${repeatLabel}: экспорт от ${exportDateTime(current.created_at)}`} onClick={() => repeat.onRepeat(request, needsChange)}>{repeatLabel}</button>
        : <span aria-hidden="true" />}
  </li>;
}

export function ExportList({ organizationId, repeat }: { readonly organizationId: string; readonly repeat?: ExportRepeat }) {
  const query = useExports(organizationId);
  const jobs = query.data?.pages.flatMap((page) => page.items) ?? [];
  return <section aria-labelledby="exports-title" className={panelClass}>
    <h2 id="exports-title" className="text-lg font-semibold">Ваши экспорты</h2>
    <p className="text-sm text-text-secondary">Здесь экспорты, которые запустили вы, новые сверху. Экспорты других участников организации в списке не показываются. Файл хранится 7 дней после сборки.</p>
    <DataBlock query={firstPagesQuery(query)} loading={LOADING} failureTitle="Экспорты не загрузились"
      isEmpty={() => jobs.length === 0} empty={<p className="text-sm text-text-secondary">{EMPTY_TEXT}</p>}
      render={() => <>
        <ul className="flex flex-col">{jobs.map((job) => <ExportRow key={job.id} organizationId={organizationId} job={job} repeat={repeat} />)}</ul>
        {query.hasNextPage ? <MorePagesButton isFetching={query.isFetchingNextPage} hasFailed={query.isFetchNextPageError} onFetch={() => { void query.fetchNextPage(); }} /> : null}
      </>} />
  </section>;
}
