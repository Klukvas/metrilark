"use client";

import { useQuery } from "@tanstack/react-query";
import { useId, useState } from "react";

import { buttonClass, panelClass, QueryState } from "@/components/management/ui";
import { CreateReadTokenDialog } from "@/components/read-tokens/create-read-token-dialog";
import { ReadTokenTable } from "@/components/read-tokens/read-token-table";
import { unwrap } from "@/lib/api/client";
import type { components } from "@/lib/api/schema.gen";
import { guardEpoch } from "@/lib/query/epoch";
import { refreshAfterWrite } from "@/lib/query/refresh-after-write";
import { ACTIVE_TOKEN_LIMIT, isAtLimit, readTokensKey } from "@/lib/read-tokens/token-rules";
import { useServices } from "@/lib/services";
import { useNow } from "@/lib/time/use-now";

type ReadTokenList = components["schemas"]["ReadTokenList"];

export function ReadTokenView({ organizationId }: { readonly organizationId: string }) {
  const { api, epoch, queryClient } = useServices();
  const [creating, setCreating] = useState(false);
  const limitId = useId();
  const now = useNow();
  const queryKey = readTokensKey(organizationId);
  const tokens = useQuery({
    queryKey,
    queryFn: guardEpoch(epoch, async (signal) => unwrap(await api.GET("/v1/orgs/{org_id}/read-tokens", { params: { path: { org_id: organizationId } }, signal }))),
  });
  const refresh = async () => { await refreshAfterWrite(queryClient, { queryKey }); };
  // Marked in the cache first: a revoked key must not read «Действует» if the list cannot be reread.
  const markRevoked = async (tokenId: string) => {
    await queryClient.cancelQueries({ queryKey });
    const revokedAt = new Date().toISOString();
    queryClient.setQueryData<ReadTokenList>(queryKey, (list) => list && { items: list.items.map((token) => token.id === tokenId ? { ...token, revoked_at: token.revoked_at ?? revokedAt } : token) });
    await refresh();
  };
  const atLimit = isAtLimit(tokens.data?.items ?? [], now);
  return <div className="space-y-4">
    <h1 className="text-2xl font-semibold">Ключи чтения</h1>
    <p className="text-sm text-text-secondary">Ключ чтения даёт программе доступ только к отчётам этой организации: отправлять события и что-либо менять с ним нельзя. Он перестаёт действовать после смены пароля, смены email или восстановления доступа. Свои ключи видите только вы.</p>
    {/* `aria-disabled` keeps the button focusable: the dialog returns focus here even after the fifth key. */}
    <button type="button" className={buttonClass} aria-disabled={atLimit || undefined} aria-describedby={atLimit ? limitId : undefined} onClick={() => { if (!atLimit) setCreating(true); }}>Создать ключ</button>
    {atLimit && <p id={limitId} className="text-sm text-text-secondary">Действующих ключей уже {ACTIVE_TOKEN_LIMIT} — это предел. Отзовите ненужный ключ, чтобы создать новый.</p>}
    <QueryState query={tokens} isEmpty={tokens.data?.items.length === 0} empty={<div className={panelClass}><p>Ключей пока нет. Создайте ключ для программы, которой нужны отчёты.</p></div>}>
      <ReadTokenTable organizationId={organizationId} tokens={tokens.data?.items ?? []} now={now} onRevoked={markRevoked} />
    </QueryState>
    {creating && <CreateReadTokenDialog organizationId={organizationId} onClose={() => setCreating(false)} onChanged={refresh} />}
  </div>;
}
