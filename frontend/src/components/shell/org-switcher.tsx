"use client";

import { Switcher, switcherLinkClass } from "@/components/shell/switcher";
import { useSession } from "@/lib/queries";

/**
 * Organization picker at the top of the sidebar (plan). The links are plain
 * anchors: switching is a full page load, which drops the client cache, the
 * router cache and every running request of the previous organization at
 * once (ADR-0003 п. 6: «Смена организации полностью очищает клиентский кеш»).
 */
export function OrgSwitcher({ organizationId }: { readonly organizationId: string }) {
  const session = useSession();
  const organizations = session.data?.organizations ?? [];
  const current = organizations.find((organization) => organization.id === organizationId);

  return <div className="flex flex-col gap-2">{(
    <Switcher
      label="Организация"
      currentLabel={current?.name ?? "Загрузка…"}
      items={organizations.map((organization) => ({
        id: organization.id,
        label: organization.name,
        href: `/o/${organization.id}/projects`,
      }))}
      renderLink={(item) => (
        // A full navigation on purpose, see the component comment.
        <a
          href={item.href}
          aria-current={item.id === organizationId ? "true" : undefined}
          className={switcherLinkClass(item.id === organizationId)}
        >
          {item.label}
        </a>
      )}
    />
  )}<a href="/organizations/new" className="flex min-h-11 items-center px-2 text-sm underline">Создать организацию</a></div>;
}
