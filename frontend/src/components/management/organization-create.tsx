"use client";

import Link from "next/link";

import { ActionFeedback, Field, QueryState, formClass, linkButtonClass, primaryButtonClass } from "@/components/management/ui";
import { formText, ORGANIZATION_TRIAL_TEXT } from "@/components/management/organization-queries";
import { useAction } from "@/lib/actions/use-action";
import { unwrap } from "@/lib/api/client";
import { useSession } from "@/lib/queries";
import { useServices } from "@/lib/services";

export function OrganizationCreate() {
  const { api } = useServices();
  const action = useAction();
  const session = useSession();
  return <section className="mx-auto max-w-xl space-y-6 p-6">
    <nav aria-label="Кабинет" className="flex flex-wrap gap-4 text-sm"><Link className={linkButtonClass} href="/">К организациям</Link><Link className={linkButtonClass} href="/account">Аккаунт</Link></nav>
    <h1 className="text-2xl font-semibold">Новая организация</h1>
    <QueryState query={session}>{session.data && <>
    <p className="text-sm text-text-secondary">{session.data.user.trial_available ? ORGANIZATION_TRIAL_TEXT.available : ORGANIZATION_TRIAL_TEXT.unavailable}</p>
    <form className={formClass} onSubmit={(event) => {
      event.preventDefault();
      const name = formText(new FormData(event.currentTarget), "name");
      void action.run(async () => {
        const organization = unwrap(await api.POST("/v1/orgs", { body: { name } }));
        // Organization changes require a full document load to discard old caches.
        // eslint-disable-next-line @next/next/no-location-assign-relative-destination
        window.location.assign(`/o/${organization.id}/manage-projects`);
      });
    }}>
      <Field label="Название организации" name="name" autoComplete="organization" required maxLength={100} error={action.fieldError("name")} />
      <ActionFeedback action={action} operation="createOrganization" />
      <button className={primaryButtonClass} disabled={action.pending || action.remaining > 0}>Создать организацию</button>
    </form>
    </>}</QueryState>
  </section>;
}
