"use client";

import { useState } from "react";

import { secondaryButtonClass } from "@/components/controls";
import type { Snippet } from "@/lib/integration/snippets";

type CopyState = "idle" | "copied" | "failed";

/**
 * A snippet as React text in `<pre><code>` (никакого HTML из данных) with a
 * copy button. The live region is always rendered, so «Скопировано» is
 * announced; render one block per stack (`key`) so a new snippet starts idle.
 */
export function SnippetBlock({ snippet, label }: { readonly snippet: Pick<Snippet, "code" | "notes">; readonly label: string }) {
  const [copy, setCopy] = useState<CopyState>("idle");
  const copyCode = () => {
    if (!navigator.clipboard) { setCopy("failed"); return; }
    void navigator.clipboard.writeText(snippet.code).then(() => setCopy("copied"), () => setCopy("failed"));
  };
  return <div className="flex flex-col gap-3">
    <pre role="region" aria-label={label} tabIndex={0} className="max-w-full overflow-x-auto rounded-control border border-border bg-surface-raised p-3 text-xs leading-relaxed"><code data-testid="snippet-code">{snippet.code}</code></pre>
    <div className="flex flex-wrap items-center gap-3">
      <button type="button" className={secondaryButtonClass} onClick={copyCode}>Скопировать</button>
      <p role="status" aria-live="polite" className="text-sm text-text-secondary">{copy === "copied" ? "Скопировано" : ""}</p>
    </div>
    {copy === "failed" ? <p role="alert" className="text-sm text-danger">Не удалось скопировать. Выделите код и скопируйте вручную.</p> : null}
    <ul className="flex list-disc flex-col gap-1 pl-5 text-sm text-text-secondary">{snippet.notes.map((note) => <li key={note}>{note}</li>)}</ul>
  </div>;
}
