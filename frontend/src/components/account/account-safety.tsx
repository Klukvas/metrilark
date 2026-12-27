"use client";

import { useState } from "react";

import { AuthFeedback } from "@/components/auth/ui";
import { accountPanelClass, destructiveButtonClass, secondaryButtonClass } from "@/components/controls";
import { Dialog } from "@/components/management/ui";
import { useAction } from "@/lib/actions/use-action";
import { unwrap } from "@/lib/api/client";
import { ApiError } from "@/lib/api/errors";
import type { components } from "@/lib/api/schema.gen";
import { useServices } from "@/lib/services";
import { parseOrganizationId } from "@/lib/url/ids";

const deletionText = "Аккаунт будет удалён сразу, отменить это нельзя. Вы потеряете доступ ко всем организациям; вернуть доступ можно только новым приглашением. Данные организаций не удаляются. Резервные копии с вашим адресом истекут не позже чем через 35 дней";

export function AccountSafety({ organizations }: { readonly organizations: components["schemas"]["OrganizationSummary"][] }) {
  const { api, loseAccess } = useServices();
  const logout = useAction();
  const deletion = useAction();
  const [confirming, setConfirming] = useState(false);
  const signOut = () => void logout.run(async () => {
    unwrap(await api.POST("/auth/logout"));
    loseAccess("session_ended");
  });
  const deleteAccount = () => void deletion.run(async () => {
    unwrap(await api.DELETE("/me"));
    loseAccess("session_ended");
  });
  const soleOwner = deletion.error instanceof ApiError && deletion.error.code === "sole_owner" ? deletion.error.details?.organizations ?? [] : [];
  return <section className={accountPanelClass}>
    <h2 className="text-lg font-semibold">Доступ к аккаунту</h2>
    <button type="button" onClick={signOut} className={`${secondaryButtonClass} self-start`} disabled={logout.pending || logout.remaining > 0}>Выйти из аккаунта</button>
    <AuthFeedback action={logout} />
    <button type="button" onClick={() => setConfirming(true)} className={`${destructiveButtonClass} self-start`}>Удалить аккаунт</button>
    {confirming && <Dialog title="Удалить аккаунт?" onClose={() => { if (!deletion.pending) setConfirming(false); }}>
      <div className="flex flex-col gap-4">
        <p className="text-sm">{deletionText}</p>
        <AuthFeedback action={deletion} />
        {soleOwner.length > 0 && <div className="flex flex-col gap-2 text-sm">
          <p>Передайте роль владельца в этих организациях или дождитесь окончания окна отмены их удаления:</p>
          <ul className="list-inside list-disc">{soleOwner.map((id) => {
            const safeId = parseOrganizationId(id);
            return <li key={id}>{safeId === null ? "Организация недоступна" : <a href={`/o/${safeId}/settings`} className="underline">{organizations.find((organization) => organization.id === id)?.name ?? id}</a>}</li>;
          })}</ul>
        </div>}
        <div className="flex flex-wrap gap-3">
          <button type="button" onClick={() => setConfirming(false)} className={secondaryButtonClass} disabled={deletion.pending}>Сохранить аккаунт</button>
          <button type="button" onClick={deleteAccount} className={destructiveButtonClass} disabled={deletion.pending || deletion.remaining > 0}>Удалить аккаунт навсегда</button>
        </div>
      </div>
    </Dialog>}
  </section>;
}
