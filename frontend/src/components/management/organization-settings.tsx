"use client";

import Link from "next/link";
import { useState } from "react";

import { DeletionPanel } from "@/components/deletion/deletion-panel";
import { RequestDeletionDialog } from "@/components/deletion/request-deletion-dialog";
import { formText, useOrganizations } from "@/components/management/organization-queries";
import { ActionFeedback, destructiveButtonClass, Field, formClass, panelClass, primaryButtonClass, QueryState } from "@/components/management/ui";
import { useAction } from "@/lib/actions/use-action";
import { unwrap } from "@/lib/api/client";
import { useServices } from "@/lib/services";
import { auditHref, AUDIT_TITLE } from "@/lib/settings/settings-routes";

export function OrganizationSettings({ organizationId }: { readonly organizationId: string }) {
  const organizations = useOrganizations();
  const organization = organizations.data?.items.find((item) => item.id === organizationId);
  return <div className="space-y-6"><h1 className="text-2xl font-semibold">Настройки организации</h1>
    <QueryState query={organizations}>
      {organization ? <OrganizationForm key={organization.id} organizationId={organizationId} name={organization.name} owner={organization.role === "owner"} deleting={organization.lifecycle_state !== "active"} held={organization.registry_hold !== null} /> : <p>Организация не найдена.</p>}
    </QueryState>
    {organization?.role === "owner" && organization.registry_hold === null ? <AuditLink organizationId={organizationId} /> : null}
  </div>;
}

/** The journal is the owner's alone (4-13 R2): nobody else gets a link to a page that would refuse them. */
function AuditLink({ organizationId }: { readonly organizationId: string }) {
  return <section className={panelClass} aria-labelledby="audit-link-title">
    <h2 id="audit-link-title" className="text-lg font-semibold">{AUDIT_TITLE}</h2>
    <p className="text-sm">Кто и когда менял роли, ключи, настройки проектов и подписку.</p>
    <Link href={auditHref(organizationId)} className="self-start underline underline-offset-4">Открыть журнал аудита</Link>
  </section>;
}

function OrganizationForm({ organizationId, name, owner, deleting, held }: { readonly organizationId: string; readonly name: string; readonly owner: boolean; readonly deleting: boolean; readonly held: boolean }) {
  const { api, queryClient } = useServices();
  const action = useAction();
  const [confirming, setConfirming] = useState(false);
  const path = { org_id: organizationId };
  const refresh = async () => { await queryClient.invalidateQueries({ queryKey: ["organizations"] }); await queryClient.invalidateQueries({ queryKey: ["org", organizationId] }); await queryClient.invalidateQueries({ queryKey: ["session"] }); };
  if (held) return <p role="status">Доступ временно ограничен: проверяется реестр после восстановления системы.</p>;
  if (deleting) return <section className={panelClass}><h2 className="text-lg font-semibold">Организация удаляется</h2>
    <DeletionPanel target={{ type: "organization", organizationId }} />
  </section>;
  return <>
    <form className={formClass} onSubmit={(event) => {
      event.preventDefault(); const nextName = formText(new FormData(event.currentTarget), "name");
      void action.run(async () => { unwrap(await api.PATCH("/v1/orgs/{org_id}", { params: { path }, body: { name: nextName } })); await refresh(); });
    }}>
      <Field label="Название организации" name="name" defaultValue={name} autoComplete="organization" required maxLength={100} disabled={!owner} error={action.fieldError("name")} />
      {owner ? <button className={`${primaryButtonClass} self-start`} disabled={action.pending || action.remaining > 0}>Сохранить название</button> : <p>Изменять настройки может владелец организации.</p>}
      <ActionFeedback action={action} />
    </form>
    {owner && <section className={panelClass}><h2 className="text-lg font-semibold">Удаление организации</h2><p>Удаление всех проектов организации можно отменить в течение 7 дней.</p><button className={`${destructiveButtonClass} self-start`} onClick={() => setConfirming(true)}>Удалить организацию</button></section>}
    {confirming && <RequestDeletionDialog target={{ type: "organization", organizationId }} title="Удалить организацию?" confirmName={name} onClose={() => setConfirming(false)} onRequested={refresh} />}
  </>;
}
