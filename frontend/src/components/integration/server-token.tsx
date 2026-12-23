"use client";

import { useId, useState } from "react";

import { INGEST_NOT_CONFIGURED } from "@/components/integration/install-steps";
import { SnippetBlock } from "@/components/integration/snippet-block";
import { secondaryButtonClass } from "@/components/controls";
import type { IngestOrigin } from "@/lib/integration/ingest-origin";
import type { DiagnosticToken } from "@/lib/integration/integration-queries";
import { buildSnippet } from "@/lib/integration/snippets";
import { formatClock } from "@/lib/time/format";

type CopyState = "idle" | "copied" | "failed";

/** «10:15» in the project's timezone. */
export function clockTime(value: string, timezone: string): string {
  return formatClock(value, timezone);
}

/**
 * The server token, shown once (4-03 R11): a read-only field to copy from and
 * the server snippet that reads it from `METRILARK_DIAGNOSTIC_TOKEN`. The
 * caller holds the value only for its own scope and drops it on hide.
 */
export function ServerTokenPanel({ token, ingestOrigin, timezone, onHide }: { readonly token: DiagnosticToken; readonly ingestOrigin: IngestOrigin | null; readonly timezone: string; readonly onHide: () => void }) {
  const fieldId = useId();
  const [copy, setCopy] = useState<CopyState>("idle");
  const snippet = ingestOrigin === null ? null : buildSnippet("server", { publicId: "", ingestOrigin, withDiagnosticToken: true });
  const copyToken = () => {
    if (!navigator.clipboard) { setCopy("failed"); return; }
    void navigator.clipboard.writeText(token.token).then(() => setCopy("copied"), () => setCopy("failed"));
  };
  return <div className="flex flex-col gap-3 rounded-control border border-border p-3">
    <label htmlFor={fieldId} className="text-sm font-semibold">Токен для сервера</label>
    <input id={fieldId} readOnly value={token.token} autoComplete="off" spellCheck={false} className="min-h-11 w-full rounded-control border border-control-border bg-surface px-3 font-mono text-sm" onFocus={(event) => event.currentTarget.select()} />
    <p className="text-sm tabular-nums">Действует до {clockTime(token.expires_at, timezone)}, примет {token.max_events} событий.</p>
    <p className="text-sm text-text-secondary">Токен показан один раз: передайте его серверу через METRILARK_DIAGNOSTIC_TOKEN. После смены среды или ухода со страницы его здесь не будет.</p>
    <div className="flex flex-wrap items-center gap-3">
      <button type="button" className={secondaryButtonClass} onClick={copyToken}>Скопировать токен</button>
      <button type="button" className={secondaryButtonClass} onClick={onHide}>Скрыть токен</button>
      <p aria-live="polite" className="text-sm text-text-secondary">{copy === "copied" ? "Токен скопирован." : ""}</p>
    </div>
    {copy === "failed" ? <p role="alert" className="text-sm text-danger">Не удалось скопировать. Выделите токен и скопируйте вручную.</p> : null}
    {snippet ? <SnippetBlock snippet={snippet} label="Код сервера с токеном проверки" /> : <p className="text-sm text-text-secondary">{INGEST_NOT_CONFIGURED}</p>}
  </div>;
}
