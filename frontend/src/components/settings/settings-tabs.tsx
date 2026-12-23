"use client";

import Link from "next/link";
import { usePathname, useSearchParams } from "next/navigation";

import { EXPORTS_TITLE, exportsHref, projectSettingsHref, PROPERTY_KEYS_TITLE, propertyKeysHref } from "@/lib/settings/settings-routes";

/**
 * The project's settings as tabs (4-13 R2): «Основные», «Ключи свойств»,
 * «Экспорт». The environment travels between them, as the sidebar carries
 * the report context; anything else in the query (`?deletion=`) belongs to
 * its own tab and stays there.
 */

const ENVIRONMENT_PARAM = "env";
const TAB_CLASS = "inline-flex min-h-11 items-center border-b-[3px] px-3 text-sm";

function tabItems(organizationId: string, projectId: string) {
  return [
    { label: "Основные", href: projectSettingsHref(organizationId, projectId) },
    { label: PROPERTY_KEYS_TITLE, href: propertyKeysHref(organizationId, projectId) },
    { label: EXPORTS_TITLE, href: exportsHref(organizationId, projectId) },
  ] as const;
}

export function SettingsTabs({ organizationId, projectId }: { readonly organizationId: string; readonly projectId: string }) {
  const pathname = usePathname();
  const environment = useSearchParams().get(ENVIRONMENT_PARAM);
  const query = environment === null ? "" : `?${new URLSearchParams({ [ENVIRONMENT_PARAM]: environment }).toString()}`;
  return <nav aria-label="Разделы настроек проекта" className="border-b border-border">
    <ul className="flex flex-wrap gap-1">
      {tabItems(organizationId, projectId).map((tab) => {
        const isCurrent = pathname === tab.href;
        return <li key={tab.href}>
          <Link href={`${tab.href}${query}`} aria-current={isCurrent ? "page" : undefined}
            className={isCurrent ? `${TAB_CLASS} border-selected-indicator font-semibold` : `${TAB_CLASS} border-transparent hover:bg-surface-raised`}>
            {tab.label}
          </Link>
        </li>;
      })}
    </ul>
  </nav>;
}
