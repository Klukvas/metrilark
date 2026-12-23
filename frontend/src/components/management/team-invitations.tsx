"use client";

import { useQuery } from "@tanstack/react-query";
import { useState } from "react";

import { formatEventTime, formText } from "@/components/management/organization-queries";
import { ROLE_LABELS } from "@/components/management/role-labels";
import { readRole, RoleOptions } from "@/components/management/team-view";
import { ActionFeedback, buttonClass, destructiveButtonClass, Dialog, Field, formClass, inputClass, panelClass, primaryButtonClass, QueryState } from "@/components/management/ui";
import type { ActionOperation } from "@/lib/actions/messages";
import { useAction } from "@/lib/actions/use-action";
import { unwrap } from "@/lib/api/client";
import type { components } from "@/lib/api/schema.gen";
import { guardEpoch } from "@/lib/query/epoch";
import { refreshAfterWrite } from "@/lib/query/refresh-after-write";
import { EMAIL_INPUT_PROPS } from "@/lib/security/email-input";
import { useServices } from "@/lib/services";

export function TeamInvitations({ organizationId }: { readonly organizationId: string }) {
  const { api, epoch, queryClient } = useServices();
  const action = useAction();
  const path = { org_id: organizationId };
  const invitations = useQuery({ queryKey: ["org", organizationId, "invitations"],
    queryFn: guardEpoch(epoch, async (signal) => unwrap(await api.GET("/v1/orgs/{org_id}/invitations", { params: { path }, signal }))),
  });
  const refresh = async () => { await refreshAfterWrite(queryClient, { queryKey: ["org", organizationId, "invitations"] }); };
  return <section className="space-y-4"><h2 className="text-xl font-semibold">Приглашения</h2>
    <form className={formClass} onSubmit={(event) => {
      event.preventDefault(); if (action.pending || action.remaining > 0) return;
      const data = new FormData(event.currentTarget); const form = event.currentTarget;
      const email = formText(data, "email"); const role = readRole(data.get("role"));
      void action.run(async () => { unwrap(await api.POST("/v1/orgs/{org_id}/invitations", { params: { path }, body: { email, role } })); form.reset(); await refresh(); });
    }}><Field {...EMAIL_INPUT_PROPS} label="Email приглашения" name="email" autoComplete="email" error={action.fieldError("email")} />
      <label className="flex flex-col gap-1.5 text-sm"><span>Роль приглашения</span><select className={inputClass} name="role" defaultValue="viewer" disabled={action.pending || action.remaining > 0}><RoleOptions /></select></label>
      <ActionFeedback action={action} operation="createInvitation" /><button className={`${primaryButtonClass} self-start`} disabled={action.pending || action.remaining > 0}>Отправить приглашение</button>
    </form>
    <QueryState query={invitations} empty="Приглашений пока нет. Пригласите коллегу по email выше." isEmpty={invitations.data?.items.length === 0}>
      <ul className="space-y-3">{invitations.data?.items.map((invitation) => <InvitationRow key={invitation.id} organizationId={organizationId} invitation={invitation} onChange={refresh} />)}</ul>
    </QueryState>
  </section>;
}

function InvitationRow({ organizationId, invitation, onChange }: { readonly organizationId: string; readonly invitation: components["schemas"]["Invitation"]; readonly onChange: () => Promise<void> }) {
  const { api } = useServices();
  const action = useAction();
  const [confirming, setConfirming] = useState(false);
  const [operation, setOperation] = useState<ActionOperation>("resendInvitation");
  const path = { org_id: organizationId, invitation_id: invitation.id };
  const delivery = { queued: "В очереди", sent: "Письмо отправлено", failed: "Письмо не доставлено" }[invitation.delivery];
  const state = { pending: "Ожидает принятия", accepted: "Принято", expired: "Срок истёк", revoked: "Отозвано" }[invitation.state];
  return <li className={panelClass}><p className="break-all"><span className="text-text-secondary">Адрес получателя: </span>{invitation.email_display ?? "Адрес больше не хранится"}</p>
    {invitation.email_display !== invitation.email && invitation.email !== null && <p className="break-all text-sm text-text-secondary">адрес отправки: {invitation.email}</p>}
    <p>{ROLE_LABELS[invitation.role]} · {state} · {delivery}</p><p className="tabular-nums text-sm text-text-secondary">Действует до {formatEventTime(invitation.expires_at)}</p>
    {invitation.state === "pending" && <div className="flex flex-wrap gap-3"><button className={buttonClass} disabled={action.pending || action.remaining > 0} onClick={() => void action.run(async () => { setOperation("resendInvitation"); unwrap(await api.POST("/v1/orgs/{org_id}/invitations/{invitation_id}/resend", { params: { path } })); await onChange(); })}>Отправить повторно</button><button className={destructiveButtonClass} disabled={action.pending || action.remaining > 0} onClick={() => setConfirming(true)}>Отозвать приглашение</button></div>}
    <ActionFeedback action={action} operation={operation} />
    {confirming && <Dialog title="Отозвать приглашение?" onClose={() => setConfirming(false)}><p>Ссылка для {invitation.email_display} перестанет действовать. Чтобы вернуть доступ, отправьте новое приглашение.</p><ActionFeedback action={action} operation={operation} /><button className={`${destructiveButtonClass} self-start`} disabled={action.pending || action.remaining > 0} onClick={() => void action.run(async () => { setOperation("revokeInvitation"); unwrap(await api.DELETE("/v1/orgs/{org_id}/invitations/{invitation_id}", { params: { path } })); setConfirming(false); await onChange(); })}>Подтвердить отзыв приглашения</button></Dialog>}
  </li>;
}
