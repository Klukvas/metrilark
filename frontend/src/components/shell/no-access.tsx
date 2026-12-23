"use client";

import Link from "next/link";

import { primaryButtonClass, secondaryButtonClass } from "@/components/controls";
import { QueryState } from "@/components/management/ui";
import { useSession } from "@/lib/queries";

/**
 * Where a 403 `not_member` ends (the person left the organization, was
 * removed, or it is gone). Not a redirect to `/`: from there the next
 * organization could answer 403 as well and the page would loop. The
 * organization is not named: nothing about it survives the cache wipe. The
 * way on is the person's other organizations first, a new one second.
 */
export function NoAccess() {
  const session = useSession();
  const organizations = session.data?.organizations ?? [];
  const hasOthers = organizations.length > 0;
  return <section aria-labelledby="no-access-title" className="mx-auto flex max-w-xl flex-col gap-4 p-6">
    <Link prefetch={false} href="/" className="text-sm font-semibold text-text-secondary">Metrilark</Link>
    <h1 id="no-access-title" className="text-2xl font-semibold">Нет доступа к организации</h1>
    <p>У вас больше нет доступа к этой организации. Возможно, владелец убрал вас из команды или организацию удалили.</p>
    <p className="text-sm text-text-secondary">Если доступ нужен, попросите владельца организации добавить вас снова — придёт новое приглашение на почту.</p>
    <QueryState query={session}>
      {hasOthers ? <div className="flex flex-col gap-2">
        <h2 className="text-base font-semibold">Перейти в другую организацию</h2>
        <ul className="flex flex-col gap-2">
          {organizations.map((organization, index) => <li key={organization.id}>
            <a href={`/o/${organization.id}/projects`} className={`${index === 0 ? primaryButtonClass : secondaryButtonClass} w-full justify-start sm:w-auto`}>{organization.name}</a>
          </li>)}
        </ul>
      </div> : null}
    </QueryState>
    <div className="flex flex-wrap gap-3">
      <a href="/organizations/new" className={hasOthers ? secondaryButtonClass : primaryButtonClass}>Создать организацию</a>
      <a href="/account" className={secondaryButtonClass}>Аккаунт</a>
    </div>
  </section>;
}
