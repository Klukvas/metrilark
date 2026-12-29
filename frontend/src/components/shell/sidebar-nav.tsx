"use client";

import Link from "next/link";
import { useParams, usePathname, useSearchParams } from "next/navigation";

import { parseProjectId } from "@/lib/url/ids";

interface NavItem {
  readonly label: string;
  readonly href: string;
  /** Pages under this prefix belong to the item's section, e.g. the detailed reports to «Обзор». */
  readonly sectionPrefix?: string;
}

/** `page` on the item's own screen, `true` on another screen of its section. */
type Current = "page" | "true" | undefined;

function currentOf(item: NavItem, pathname: string): Current {
  if (item.href === pathname) return "page";
  return item.sectionPrefix !== undefined && pathname.startsWith(item.sectionPrefix) ? "true" : undefined;
}

function projectItems(base: string): readonly NavItem[] {
  return [
    { label: "Обзор", href: `${base}/overview`, sectionPrefix: `${base}/reports/` },
    { label: "Недавняя активность", href: `${base}/realtime` },
    { label: "Подключение и диагностика", href: `${base}/integration` },
    { label: "События", href: `${base}/events` },
    { label: "Цели", href: `${base}/goals` },
    // The editor and a funnel's report belong to the list's section.
    { label: "Воронки", href: `${base}/funnels`, sectionPrefix: `${base}/funnels/` },
    // The key registry and the export are tabs of the settings (4-13 R2).
    { label: "Настройки и ключи", href: `${base}/settings`, sectionPrefix: `${base}/settings/` },
  ];
}

function organizationItems(id: string): readonly NavItem[] {
  return [
    { label: "Управление проектами", href: `/o/${id}/manage-projects` },
    { label: "Команда", href: `/o/${id}/team` },
    // The subscription and its payment (`…/billing/plan`) belong to the usage's section (4-05 R1).
    { label: "Потребление и подписка", href: `/o/${id}/billing`, sectionPrefix: `/o/${id}/billing/` },
    // The owner's audit journal (`…/settings/audit`) belongs to the organization's settings (4-13 R2).
    { label: "Настройки организации", href: `/o/${id}/settings`, sectionPrefix: `/o/${id}/settings/` },
    // Personal tokens of this organization, next to the account they belong to (ADR-0013).
    { label: "Ключи чтения", href: `/o/${id}/read-tokens` },
    { label: "Аккаунт", href: "/account" },
  ];
}

function NavLink({ item, current, query }: { readonly item: NavItem; readonly current: Current; readonly query: string }) {
  return (
    <Link
      href={query === "" ? item.href : `${item.href}?${query}`}
      aria-current={current}
      // Selection is not carried by colour alone: a 3 px bar marks it
      // (1-07 council, UI/UX: `selected` vs surface is only 1.5:1).
      className={
        current !== undefined
          ? "block rounded-control border-l-[3px] border-selected-indicator bg-selected px-3 py-2 text-sm font-semibold text-on-selected"
          : "block rounded-control border-l-[3px] border-transparent px-3 py-2 text-sm hover:bg-surface-raised"
      }
    >
      {item.label}
    </Link>
  );
}

/**
 * Sidebar sections from the plan. Report context in the query (environment,
 * period, comparison) travels with project links; organization pages do
 * not take it.
 */
export function SidebarNav({ organizationId, isProjectMissing = false }: {
  readonly organizationId: string;
  /** The address names a project this organization does not have: no «Текущий проект» section, nothing to highlight in it. */
  readonly isProjectMissing?: boolean;
}) {
  const pathname = usePathname();
  const searchParams = useSearchParams();
  const params = useParams<{ project?: string }>();
  const projectId = params.project === undefined ? null : parseProjectId(params.project);
  const projectsItem: NavItem = { label: "Проекты", href: `/o/${organizationId}/projects` };
  const query = searchParams.toString();

  return (
    <nav aria-label="Разделы" className="flex flex-col gap-4">
      <ul className="flex flex-col gap-1">
        <li>
          <NavLink item={projectsItem} current={currentOf(projectsItem, pathname)} query="" />
        </li>
      </ul>
      {projectId === null || isProjectMissing ? null : (
        <div>
          <p className="px-3 pb-1 text-xs text-text-secondary">Текущий проект</p>
          <ul className="flex flex-col gap-1">
            {projectItems(`/o/${organizationId}/p/${projectId}`).map((item) => (
              <li key={item.label}>
                <NavLink item={item} current={currentOf(item, pathname)} query={query} />
              </li>
            ))}
          </ul>
        </div>
      )}
      <ul className="flex flex-col gap-1">
        {organizationItems(organizationId).map((item) => (
          <li key={item.label}>
            <NavLink item={item} current={currentOf(item, pathname)} query="" />
          </li>
        ))}
      </ul>
    </nav>
  );
}
