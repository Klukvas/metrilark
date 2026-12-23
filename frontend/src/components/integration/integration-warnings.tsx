"use client";

import Link from "next/link";
import { useId } from "react";

import type { Environment } from "@/lib/integration/integration-queries";
import type { ProjectRef } from "@/lib/query/keys";
import type { Diagnostics } from "@/lib/reports/types";
import { formatDate } from "@/lib/time/format";

/**
 * Warnings of the connection screen (4-03 S3):
 * - no domains while the environment's hostname filter is on — the filter
 *   then lets everything through (ADR-0004 п. 9);
 * - an outdated SDK version seen in the last 30 days (operations «Версии
 *   SDK»: the banner of the diagnostics screen), with its end of support.
 * Data still loading (`undefined`) warns about nothing.
 */

type SdkVersion = Diagnostics["sdk_versions"][number];

interface IntegrationWarningsProps {
  readonly project: ProjectRef;
  readonly environment: Environment | undefined;
  readonly domains: readonly string[] | undefined;
  readonly sdkVersions: readonly SdkVersion[];
  /** The project's timezone: the end of support is a date there. */
  readonly timezone: string;
}

export function projectSettingsHref(project: ProjectRef): string {
  return `/o/${encodeURIComponent(project.organizationId)}/p/${encodeURIComponent(project.projectId)}/settings`;
}

function supportEndText(version: SdkVersion, timezone: string): string {
  const name = `Версия ${version.name} ${version.version} устаревает`;
  if (version.support_ends_at === null) return `${name}.`;
  return `${name}: поддержка до ${formatDate(version.support_ends_at, timezone)}.`;
}

export function IntegrationWarnings({ project, environment, domains, sdkVersions, timezone }: IntegrationWarningsProps) {
  const titleId = useId();
  const hasNoDomainsForFilter = environment?.hostname_filter_enabled === true && domains?.length === 0;
  const outdated = sdkVersions.filter((version) => version.outdated);
  if (!hasNoDomainsForFilter && outdated.length === 0) return null;
  return <section aria-labelledby={titleId} className="rounded-card border border-warning bg-warning-subtle p-4 text-sm">
    <h2 id={titleId} className="mb-2 font-semibold">Требует внимания</h2>
    <ul className="flex flex-col gap-3">
      {hasNoDomainsForFilter ? <li className="flex flex-col gap-1">
        <p className="font-semibold">Нет доменов — фильтр hostname не действует.</p>
        <p>Фильтр среды {environment.name} включён, но у проекта нет доменов, поэтому события принимаются с любого сайта.</p>
        <Link className="self-start underline" href={projectSettingsHref(project)}>Добавить домен в настройках проекта</Link>
      </li> : null}
      {outdated.map((version) => <li key={`${version.source_class}/${version.name}/${version.version}`} className="flex flex-col gap-1">
        <p className="font-semibold">{supportEndText(version, timezone)}</p>
        <p>Обновите SDK до последней версии.{version.public_browser_unchecked ? " Браузерные версии не проверяются: версию сообщает сам сайт." : ""}</p>
      </li>)}
    </ul>
  </section>;
}
