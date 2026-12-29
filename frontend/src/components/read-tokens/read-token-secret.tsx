"use client";

import { useEffect, useRef, useState } from "react";

import { SnippetBlock } from "@/components/integration/snippet-block";
import { buttonClass } from "@/components/management/ui";
import { mcpEnvironment } from "@/lib/read-tokens/token-rules";

type CopyState = "ready" | "copied" | "failed";

/** The one time the secret is on screen. Rendered in the browser only, after the create request. */
export function ReadTokenSecret({ organizationId, secret, onClose }: { readonly organizationId: string; readonly secret: string; readonly onClose: () => void }) {
  const [copy, setCopy] = useState<CopyState>("ready");
  const copyRef = useRef<HTMLButtonElement>(null);
  // The submitted form is gone: without this the focus drops to the page.
  useEffect(() => { copyRef.current?.focus(); }, []);
  const copySecret = () => {
    if (!navigator.clipboard) { setCopy("failed"); return; }
    void navigator.clipboard.writeText(secret).then(() => setCopy("copied"), () => setCopy("failed"));
  };
  const snippet = {
    code: mcpEnvironment(window.location.origin, organizationId, secret),
    notes: ["Не добавляйте ключ в репозиторий, URL и браузерный код."],
  };
  return <div className="space-y-4">
    <p>Ключ показан один раз. Скопируйте его сейчас: после закрытия диалога он больше не будет показан.</p>
    <code data-testid="read-token-secret" className="block select-all break-all rounded-control border border-control-border p-3 text-sm">{secret}</code>
    <div className="flex flex-wrap items-center gap-3">
      <button ref={copyRef} type="button" className={buttonClass} onClick={copySecret}>Скопировать ключ</button>
      {/* Always mounted: a live region added together with its text is not announced. */}
      <p role="status" aria-live="polite" className="text-sm text-text-secondary">{copy === "copied" ? "Ключ скопирован." : ""}</p>
    </div>
    {copy === "failed" && <p role="alert">Не удалось скопировать. Выделите ключ и скопируйте вручную.</p>}
    <p className="text-sm text-text-secondary">Переменные окружения для MCP-сервера:</p>
    <SnippetBlock label="Переменные окружения для MCP-сервера" snippet={snippet} />
    <button type="button" className={buttonClass} onClick={onClose}>Я сохранил ключ</button>
  </div>;
}
