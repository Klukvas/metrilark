"use client";

import { useQuery } from "@tanstack/react-query";

import { PreviousPublicId, PublicIdRotation } from "@/components/management/public-id-rotation";
import { ActionFeedback, buttonClass, panelClass, QueryState } from "@/components/management/ui";
import { useAction } from "@/lib/actions/use-action";
import { unwrap } from "@/lib/api/client";
import type { components } from "@/lib/api/schema.gen";
import { guardEpoch } from "@/lib/query/epoch";
import { queryKeys } from "@/lib/query/keys";
import { useServices } from "@/lib/services";

export function EnvironmentManagement({ organizationId, projectId, canManage }: { readonly organizationId: string; readonly projectId: string; readonly canManage: boolean }) {
  const { api, epoch, queryClient } = useServices();
  // The rotation writes its answer under the same key (`rotatePublicId`).
  const queryKey = queryKeys.environments({ organizationId, projectId });
  const environments = useQuery({ queryKey, queryFn: guardEpoch(epoch, async (signal) => unwrap(await api.GET("/v1/orgs/{org_id}/projects/{project_id}/environments", { params: { path: { org_id: organizationId, project_id: projectId } }, signal }))) });
  const refresh = async () => { await queryClient.invalidateQueries({ queryKey }); };
  return <section className="space-y-4"><h2 className="text-xl font-semibold">Среды</h2><p className="text-sm text-text-secondary">production — рабочий трафик, staging — проверка установки. Публичный идентификатор используется только в браузерном трекере.</p>
    <QueryState query={environments} empty="Среды не найдены. Повторите загрузку или обратитесь к администратору." isEmpty={environments.data?.items.length === 0}><ul className="space-y-3">{environments.data?.items.map((environment) => <EnvironmentRow key={environment.name} organizationId={organizationId} projectId={projectId} environment={environment} canManage={canManage} onChange={refresh} />)}</ul></QueryState>
  </section>;
}

function EnvironmentRow({ organizationId, projectId, environment, canManage, onChange }: { readonly organizationId: string; readonly projectId: string; readonly environment: components["schemas"]["Environment"]; readonly canManage: boolean; readonly onChange: () => Promise<void> }) {
  const { api } = useServices();
  const action = useAction();
  const path = { org_id: organizationId, project_id: projectId, environment: environment.name };
  return <li className={panelClass}><h3 className="font-semibold">{environment.name}</h3><p className="break-all font-mono text-sm">{environment.public_id}</p>
    <PreviousPublicId environment={environment} />
    <p className="text-sm">Фильтр hostname: {environment.hostname_filter_enabled ? "включён" : "выключен"}. Без доменов проекта фильтр не действует.</p>
    {canManage && <div className="flex flex-wrap gap-3"><button className={buttonClass} disabled={action.pending || action.remaining > 0} onClick={() => void action.run(async () => { unwrap(await api.PATCH("/v1/orgs/{org_id}/projects/{project_id}/environments/{environment}", { params: { path }, body: { hostname_filter_enabled: !environment.hostname_filter_enabled } })); await onChange(); })}>{environment.hostname_filter_enabled ? "Выключить фильтр hostname" : "Включить фильтр hostname"}</button><PublicIdRotation project={{ organizationId, projectId }} environment={environment} /></div>}
    <ActionFeedback action={action} />
  </li>;
}
