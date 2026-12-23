"use client";

import Link from "next/link";
import { useEffect, useState, type ReactNode } from "react";

import { primaryButtonClass, secondaryButtonClass } from "@/components/controls";
import { LoadingBlock } from "@/components/states";
import { useProjects } from "@/lib/queries";

/**
 * A project of this organization or a calm «Проект не найден». The list of
 * projects is the evidence: it holds every project of the organization, the
 * ones being deleted included, so a missing id is a wrong link or a project
 * that is gone. The screens below then never mount, and no loading
 * placeholders («Загрузка…», «Период загружается», goals that cannot load)
 * hang over a project that does not exist. A failed or pending list lets the
 * screens render as before: each has its own error state. A list that was
 * cached before the project was created is read again once before judging.
 */
export function ProjectGate({ organizationId, projectId, children }: { readonly organizationId: string; readonly projectId: string; readonly children: ReactNode }) {
  const projects = useProjects(organizationId);
  const [mountedAt] = useState(() => Date.now());
  // A failed read judges nothing: the screens below have their own error states.
  const isListed = projects.isError || (projects.data?.items.some((project) => project.id === projectId) ?? true);
  // An answer that arrived while this screen was open is already current.
  const needsRecheck = !isListed && projects.dataUpdatedAt < mountedAt;
  const { refetch, isFetching } = projects;

  // A stale list is already being read again by the query itself.
  useEffect(() => {
    if (needsRecheck && !isFetching) void refetch();
  }, [needsRecheck, isFetching, refetch]);

  if (needsRecheck || (!isListed && projects.isFetching)) return <LoadingBlock label="Проверяем проект" />;
  if (isListed) return children;
  return <ProjectNotFound organizationId={organizationId} />;
}

function ProjectNotFound({ organizationId }: { readonly organizationId: string }) {
  return <section aria-labelledby="project-not-found-title" className="flex max-w-xl flex-col gap-3">
    <h1 id="project-not-found-title" className="text-2xl font-semibold">Проект не найден</h1>
    <p>В этой организации нет проекта с таким адресом. Возможно, ссылка устарела или проект удалили.</p>
    <div className="flex flex-wrap gap-3">
      <Link href={`/o/${organizationId}/projects`} className={primaryButtonClass}>К списку проектов</Link>
      <Link href={`/o/${organizationId}/manage-projects`} className={secondaryButtonClass}>Управление проектами</Link>
    </div>
  </section>;
}
