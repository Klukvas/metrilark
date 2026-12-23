"use client";

import { useQuery } from "@tanstack/react-query";
import { useEffect, useRef, useState } from "react";

import { formatEventTime, formText } from "@/components/management/organization-queries";
import { ActionFeedback, buttonClass, destructiveButtonClass, Dialog, Field, formLayoutClass, inputClass, panelClass, primaryButtonClass, QueryState } from "@/components/management/ui";
import { useAction } from "@/lib/actions/use-action";
import { unwrap } from "@/lib/api/client";
import type { components } from "@/lib/api/schema.gen";
import { guardEpoch, StaleEpochError } from "@/lib/query/epoch";
import { refreshAfterWrite } from "@/lib/query/refresh-after-write";
import { useServices } from "@/lib/services";

export function KeyManagement({ organizationId, projectId, canManage }: { readonly organizationId: string; readonly projectId: string; readonly canManage: boolean }) {
  const { api, epoch, queryClient } = useServices();
  const [creating, setCreating] = useState(false);
  const path = { org_id: organizationId, project_id: projectId };
  const queryKey = ["org", organizationId, "project", projectId, "backend-keys"];
  const keys = useQuery({ queryKey, queryFn: guardEpoch(epoch, async (signal) => unwrap(await api.GET("/v1/orgs/{org_id}/projects/{project_id}/keys", { params: { path }, signal }))) });
  const refresh = async () => { await refreshAfterWrite(queryClient, { queryKey }); };
  return <section className="space-y-4"><h2 className="text-xl font-semibold">Серверные ключи</h2><p className="text-sm text-text-secondary">Серверный ключ (backend key) предназначен для отправки событий с сервера. Для ротации выпустите новый ключ, обновите сервис и отзовите старый.</p>
    {canManage && <button className={buttonClass} onClick={() => setCreating(true)}>Выпустить ключ</button>}
    <QueryState query={keys} empty={<div className={panelClass}><p>{canManage ? "Ключей пока нет. Выпустите ключ для серверного сервиса выше." : "Ключей пока нет."}</p></div>} isEmpty={keys.data?.items.length === 0}>
      <ul className="space-y-3">{keys.data?.items.map((key) => <KeyRow key={key.id} organizationId={organizationId} projectId={projectId} backendKey={key} canManage={canManage} onChange={refresh} />)}</ul>
    </QueryState>
    {creating && <CreateKeyDialog organizationId={organizationId} projectId={projectId} onClose={() => setCreating(false)} onCreated={refresh} />}
  </section>;
}

function CreateKeyDialog({ organizationId, projectId, onClose, onCreated }: { readonly organizationId: string; readonly projectId: string; readonly onClose: () => void; readonly onCreated: () => Promise<void> }) {
  const { api, epoch } = useServices();
  const action = useAction();
  const [secret, setSecret] = useState<string | null>(null);
  const [copyState, setCopyState] = useState<"ready" | "copied" | "failed">("ready");
  const mounted = useRef(true);
  useEffect(() => { mounted.current = true; return () => { mounted.current = false; }; }, []);
  return <Dialog title={secret === null ? "Новый серверный ключ" : "Сохраните секретный ключ"} onClose={onClose}>
    {secret === null ? <form className={formLayoutClass} onSubmit={(event) => {
      event.preventDefault(); const data = new FormData(event.currentTarget);
      const name = formText(data, "name"); const environment = data.get("environment") === "staging" ? "staging" : "production";
      const expiry = formText(data, "expires_at");
      void action.run(async () => {
        const generation = epoch.current();
        const created = unwrap(await api.POST("/v1/orgs/{org_id}/projects/{project_id}/keys", { params: { path: { org_id: organizationId, project_id: projectId } }, body: { name, environment, ...(expiry ? { expires_at: new Date(expiry).toISOString() } : {}) } }));
        if (generation !== epoch.current()) throw new StaleEpochError();
        if (!mounted.current) { await onCreated(); return; }
        setSecret(created.secret); await onCreated();
      });
    }}><Field label="Название ключа" name="name" autoComplete="off" required maxLength={100} error={action.fieldError("name")} />
      <label className="flex flex-col gap-1.5 text-sm font-semibold"><span className="block">Среда ключа</span><select className={inputClass} name="environment" defaultValue="production"><option value="production">production</option><option value="staging">staging</option></select></label>
      <Field label="Срок действия (необязательно, местное время)" name="expires_at" type="datetime-local" autoComplete="off" error={action.fieldError("expires_at")} />
      <p className="text-sm text-text-secondary">Секрет появится один раз в этом диалоге. Если закрыть его до завершения запроса, проверьте список ключей и отзовите ключ, секрет которого не сохранили.</p>
      <ActionFeedback action={action} operation="createBackendKey" /><button className={primaryButtonClass} disabled={action.pending || action.remaining > 0}>Создать ключ</button>
    </form> : <div className="space-y-4"><p>Ключ показан один раз. Скопируйте его в безопасное хранилище: после закрытия диалога восстановить секрет нельзя.</p>
      <p>Не вставляйте ключ в браузерный код, URL и публичные репозитории.</p>
      <code data-testid="backend-key-secret" className="block select-all break-all rounded-control border border-control-border p-3 text-sm">{secret}</code>
      <button className={buttonClass} onClick={() => {
        if (!navigator.clipboard) { setCopyState("failed"); return; }
        void navigator.clipboard.writeText(secret).then(() => setCopyState("copied"), () => setCopyState("failed"));
      }}>Скопировать ключ</button>
      {copyState === "copied" && <p role="status">Ключ скопирован.</p>}{copyState === "failed" && <p role="alert">Не удалось скопировать. Выделите ключ и скопируйте вручную.</p>}
      <button className={buttonClass} onClick={onClose}>Я сохранил ключ</button>
    </div>}
  </Dialog>;
}

function KeyRow({ organizationId, projectId, backendKey, canManage, onChange }: { readonly organizationId: string; readonly projectId: string; readonly backendKey: components["schemas"]["BackendKey"]; readonly canManage: boolean; readonly onChange: () => Promise<void> }) {
  const { api } = useServices();
  const action = useAction();
  const [confirming, setConfirming] = useState(false);
  const [now, setNow] = useState(Date.now);
  useEffect(() => { const timer = setInterval(() => setNow(Date.now()), 60_000); return () => clearInterval(timer); }, []);
  const expired = backendKey.expires_at ? new Date(backendKey.expires_at).getTime() <= now : false;
  const active = !backendKey.revoked_at && !expired;
  return <li className={panelClass}><h3 className="font-semibold">{backendKey.name}</h3><p className="font-mono text-sm">{backendKey.prefix}…{backendKey.display_suffix}</p><p>{backendKey.environment} · {backendKey.revoked_at ? "Отозван" : expired ? "Истёк" : "Действует"}</p>
    <p className="text-sm tabular-nums">Последнее использование: {backendKey.last_used_at ? formatEventTime(backendKey.last_used_at) : "ещё не использовался"}.</p>
    {backendKey.expires_at && <p className="text-sm tabular-nums">Действует до {formatEventTime(backendKey.expires_at)}.</p>}
    {backendKey.unused_90d && <p className="text-sm text-text-secondary">Не использовался 90 дней.</p>}
    {backendKey.browser_use_seen_at && <p role="alert" className="text-sm text-danger">Используется из браузера — перевыпустите ключ.</p>}
    {canManage && active && <button className={destructiveButtonClass} onClick={() => setConfirming(true)}>Отозвать ключ</button>}<ActionFeedback action={action} />
    {confirming && <Dialog title={`Отозвать ключ «${backendKey.name}»?`} onClose={() => setConfirming(false)}><p>Отзыв нельзя отменить. Сервис с этим ключом перестанет передавать события не позже чем через 60 секунд. Сначала настройте новый ключ.</p><ActionFeedback action={action} /><button className={destructiveButtonClass} disabled={action.pending || action.remaining > 0} onClick={() => void action.run(async () => { unwrap(await api.DELETE("/v1/orgs/{org_id}/projects/{project_id}/keys/{key_id}", { params: { path: { org_id: organizationId, project_id: projectId, key_id: backendKey.id } } })); setConfirming(false); await onChange(); })}>Подтвердить отзыв ключа</button></Dialog>}
  </li>;
}
