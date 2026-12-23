"use client";

import { useEffect, useRef, useState } from "react";

import { ActionFeedback, primaryButtonClass, secondaryButtonClass } from "@/components/management/ui";
import { useAction } from "@/lib/actions/use-action";
import { ApiError } from "@/lib/api/errors";
import { exportFileHref, fetchFreshExport, type ExportJob } from "@/lib/exports/export-queries";
import { EXPORT_EXPIRED_TEXT, EXPORT_NOT_READY_TEXT, formatBytes, isDownloadable } from "@/lib/exports/export-texts";
import { useServices } from "@/lib/services";

/**
 * Download of a ready export (4-13 S3, R4). «Скачать» first reads the job
 * again: only a fresh `ready` with `expires_at` ahead turns into the link to
 * the API, which the browser follows itself (with `Range`, without holding
 * a gigabyte in memory). A job that expired or is not ready meanwhile — or a
 * 410 `export_expired` / 409 `export_not_ready` — becomes the row's state,
 * never a broken link. There are no presigned links.
 */

export type DownloadCheck = "expired" | "not_ready";

/** What a refused check means for the row; null for a refusal the action shows itself. */
export function refusalOf(error: unknown): DownloadCheck | null {
  if (!(error instanceof ApiError)) return null;
  if (error.status === 410 || error.code === "export_expired") return "expired";
  if (error.status === 409 && error.code === "export_not_ready") return "not_ready";
  return null;
}

interface ExportDownloadProps {
  readonly organizationId: string;
  readonly job: ExportJob;
  /** The fresh job, so the row's state follows it. */
  readonly onFresh: (job: ExportJob) => void;
}

export function ExportDownload({ organizationId, job, onFresh }: ExportDownloadProps) {
  const services = useServices();
  const action = useAction();
  const [link, setLink] = useState<ExportJob | null>(null);
  const [check, setCheck] = useState<DownloadCheck | null>(null);
  const linkRef = useRef<HTMLAnchorElement>(null);
  useEffect(() => { if (link !== null) linkRef.current?.focus(); }, [link]);

  const isBusy = action.pending || action.remaining > 0;
  const runCheck = () => action.run(async () => {
    setCheck(null);
    try {
      const fresh = await fetchFreshExport(services, organizationId, job.id);
      onFresh(fresh);
      if (isDownloadable(fresh, Date.now())) setLink(fresh);
      else setCheck(fresh.state === "queued" || fresh.state === "running" ? "not_ready" : "expired");
    } catch (error) {
      const refusal = refusalOf(error);
      if (refusal === null) throw error;
      // The refusal carries no job, so the row learns the file is gone from here and shows one state.
      if (refusal === "expired") onFresh({ ...job, state: "expired" });
      setCheck(refusal);
    }
  });
  const prepare = () => { if (!isBusy) void runCheck(); };

  if (check !== null) return <p className="text-sm">{check === "expired" ? EXPORT_EXPIRED_TEXT : EXPORT_NOT_READY_TEXT}</p>;
  if (link !== null) {
    const size = typeof link.size_bytes === "number" ? `, ${formatBytes(link.size_bytes)}` : "";
    return <a ref={linkRef} href={exportFileHref(organizationId, link.id)} download className={`${primaryButtonClass} self-start`}>Скачать файл{size}</a>;
  }
  return <div className="flex flex-col gap-2">
    <button type="button" className={`${secondaryButtonClass} self-start`} aria-disabled={isBusy || undefined} onClick={prepare}>
      {action.pending ? "Проверяем файл…" : "Скачать"}
    </button>
    <ActionFeedback action={action} operation="getExport" />
  </div>;
}
