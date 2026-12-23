"use client";

import { useQuery } from "@tanstack/react-query";
import { useId, useState } from "react";

import { useOrganizations } from "@/components/management/organization-queries";
import { readRole, ROLE_LABELS } from "@/components/management/role-labels";
import { TeamInvitations } from "@/components/management/team-invitations";
import { ActionFeedback, buttonClass, destructiveButtonClass, Dialog, formClass, formLayoutClass, inputClass, primaryButtonClass, QueryState } from "@/components/management/ui";
import { useAction } from "@/lib/actions/use-action";
import { unwrap } from "@/lib/api/client";
import type { components } from "@/lib/api/schema.gen";
import { useSession } from "@/lib/queries";
import { guardEpoch } from "@/lib/query/epoch";
import { useServices } from "@/lib/services";
import { formatDate } from "@/lib/time/format";

type Member = components["schemas"]["Member"];
export { readRole } from "@/components/management/role-labels";

export function RoleOptions() {
  return <><option value="viewer">{ROLE_LABELS.viewer}</option><option value="admin">{ROLE_LABELS.admin}</option><option value="owner">{ROLE_LABELS.owner}</option></>;
}

export function TeamView({ organizationId }: { readonly organizationId: string }) {
  const { api, epoch } = useServices();
  const organizations = useOrganizations();
  const session = useSession();
  const owner = organizations.data?.items.find((item) => item.id === organizationId)?.role === "owner";
  const members = useQuery({ queryKey: ["org", organizationId, "members"],
    queryFn: guardEpoch(epoch, async (signal) => unwrap(await api.GET("/v1/orgs/{org_id}/members", { params: { path: { org_id: organizationId } }, signal }))),
  });
  const ownerCount = members.data?.items.filter((member) => member.role === "owner").length ?? 0;
  return <div className="space-y-6"><h1 className="text-2xl font-semibold">Команда</h1>
    <QueryState query={members} empty="Участников пока нет. Обновите список или пригласите коллегу." isEmpty={members.data?.items.length === 0}>
      <p className="text-sm text-text-secondary">Даты присоединения — в UTC.</p>
      <table role="table" className="block w-full border-separate border-spacing-0 text-left text-sm xl:table">
        <caption className="sr-only">Участники организации</caption>
        <thead role="rowgroup" className="sr-only xl:not-sr-only xl:table-header-group"><tr role="row">{["Участник", "Роль", "Дата присоединения", "Действия"].map((heading) => <th key={heading} scope="col" className="px-4 pb-3 font-semibold text-text-secondary">{heading}</th>)}</tr></thead>
        <tbody role="rowgroup" className="grid gap-4 xl:table-row-group">{members.data?.items.map((member) => <MemberRow key={member.user_id} organizationId={organizationId} member={member} owner={owner} self={member.user_id === session.data?.user.id} soleOwner={member.role === "owner" && ownerCount === 1} />)}</tbody>
      </table>
    </QueryState>
    <QueryState query={organizations}>{owner ? <TeamInvitations organizationId={organizationId} /> : <p className="text-sm text-text-secondary">Приглашать коллег и управлять ролями может владелец организации.</p>}</QueryState>
  </div>;
}

function MemberRow({ organizationId, member, owner, self, soleOwner }: { readonly organizationId: string; readonly member: Member; readonly owner: boolean; readonly self: boolean; readonly soleOwner: boolean }) {
  const { api, queryClient } = useServices();
  const action = useAction();
  const [dialog, setDialog] = useState<"remove" | "transfer" | null>(null);
  const hintId = useId();
  const path = { org_id: organizationId, user_id: member.user_id };
  const refresh = async () => { await queryClient.invalidateQueries({ queryKey: ["org", organizationId, "members"] }); await queryClient.invalidateQueries({ queryKey: ["organizations"] }); await queryClient.invalidateQueries({ queryKey: ["session"] }); };
  const label = member.user_deleted ? "Удалённый пользователь" : member.name?.trim() || member.email || "Участник";
  const identity = member.user_deleted ? `${label} ${member.user_id}` : member.email && member.email !== label ? `${label} ${member.email}` : label;
  const busy = action.pending || action.remaining > 0;
  const cellClass = "block min-w-0 p-4 align-top xl:table-cell xl:border-t xl:border-border";
  return <tr role="row" className="grid min-w-0 rounded-card border border-border bg-surface xl:table-row xl:rounded-none xl:border-0">
    <td role="cell" className={cellClass}><div className="flex flex-wrap items-baseline gap-x-2"><h2 className="break-all font-semibold">{label}</h2>{self && <span className="text-text-secondary">(вы)</span>}</div>{!member.user_deleted && member.email && member.email !== label && <p className="break-all text-text-secondary">{member.email}</p>}</td>
    <td role="cell" className={cellClass}>{owner && !soleOwner ? <form className={formLayoutClass} onSubmit={(event) => {
      event.preventDefault(); if (busy) return;
      const role = readRole(new FormData(event.currentTarget).get("role"));
      void action.run(async () => { unwrap(await api.PATCH("/v1/orgs/{org_id}/members/{user_id}", { params: { path }, body: { role } })); await refresh(); });
    }}><label className="flex flex-col gap-1.5 text-sm"><span>Роль</span><select className={inputClass} name="role" aria-label={`Роль ${identity}`} defaultValue={member.role} disabled={busy}><RoleOptions /></select></label><button className={`${primaryButtonClass} self-start`} disabled={busy}>Сохранить роль</button></form> : <p><span className="text-text-secondary xl:hidden">Роль: </span>{ROLE_LABELS[member.role]}</p>}
    </td>
    <td role="cell" className={`${cellClass} tabular-nums`}><span className="mb-1 block text-text-secondary xl:hidden">Дата присоединения</span><time dateTime={member.joined_at}>{formatDate(member.joined_at, "UTC")}</time></td>
    <td role="cell" className={`${cellClass} space-y-4`}>
    {soleOwner && (owner || self) && <p id={hintId} className="max-w-xs text-text-secondary">Вы единственный владелец. Чтобы сменить роль или выйти, сначала назначьте владельцем другого участника.</p>}
    <div className="flex flex-wrap gap-3">{(owner || self) && <button className={destructiveButtonClass} disabled={busy || (self && soleOwner)} aria-describedby={self && soleOwner ? hintId : undefined} onClick={() => setDialog("remove")}>{self ? "Выйти из организации" : "Удалить участника"}</button>}{owner && !self && !member.user_deleted && <button className={buttonClass} disabled={busy} onClick={() => setDialog("transfer")}>Передать владение</button>}</div>
    <ActionFeedback action={action} />
    {dialog === "remove" && <Dialog title={self ? "Выйти из организации?" : "Удалить участника?"} onClose={() => setDialog(null)}><p>{label} потеряет доступ к организации. Восстановить доступ сможет владелец новым приглашением.</p><ActionFeedback action={action} /><button className={`${destructiveButtonClass} self-start`} disabled={busy || (self && soleOwner)} onClick={() => void action.run(async () => {
      unwrap(await api.DELETE("/v1/orgs/{org_id}/members/{user_id}", { params: { path } }));
      if (self) {
        // Leaving an organization must discard its complete client and router cache.
        // eslint-disable-next-line @next/next/no-location-assign-relative-destination
        window.location.assign("/");
      } else { setDialog(null); await refresh(); }
    })}>Подтвердить {self ? "выход" : "удаление участника"}</button></Dialog>}
    {dialog === "transfer" && <Dialog title="Передать владение?" onClose={() => setDialog(null)}><p>{label} станет владельцем. По умолчанию вы станете администратором.</p><form className={formClass} onSubmit={(event) => {
      event.preventDefault(); const keep = new FormData(event.currentTarget).get("keep_owner_role") === "on";
      void action.run(async () => { unwrap(await api.POST("/v1/orgs/{org_id}/transfer-ownership", { params: { path: { org_id: organizationId } }, body: { user_id: member.user_id, keep_owner_role: keep } })); setDialog(null); await refresh(); });
    }}><label className="flex min-h-11 items-center gap-3"><input type="checkbox" name="keep_owner_role" disabled={busy} />Сохранить за мной роль владельца</label><ActionFeedback action={action} /><button className={`${primaryButtonClass} self-start`} disabled={busy}>Подтвердить передачу владения</button></form></Dialog>}
    </td>
  </tr>;
}
