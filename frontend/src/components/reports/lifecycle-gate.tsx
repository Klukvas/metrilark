"use client";

import { useQuery, useQueryClient } from "@tanstack/react-query";
import { createContext, use, useEffect, useMemo, useState, type ReactNode } from "react";

import { DeletionPanel } from "@/components/deletion/deletion-panel";
import { LoadingBlock } from "@/components/states";
import { unwrap } from "@/lib/api/client";
import type { components } from "@/lib/api/schema.gen";
import type { DeletionTarget } from "@/lib/deletion/deletion-target";
import { guardEpoch } from "@/lib/query/epoch";
import { queryKeys } from "@/lib/query/keys";
import type { DeletingEntity, ReportFailure } from "@/lib/reports/report-failure";
import { useServices } from "@/lib/services";
import { sessionQueryOptions } from "@/lib/session/session-query";

/**
 * 409 `project_deleting` / `organization_deleting` of any report inside the gate
 * (stage-4-screens.md, «Сущность удаляется», «Удержание реестра»). The 409 is the
 * same for deletion and registry hold (G3), so the gate drops the entity's cached
 * data, re-reads `Project` (`listProjects`) or `OrganizationSummary` (the session)
 * and picks the screen by `registry_hold` (D6). Deletion shows the deletion
 * panel of 4-05 (D7): its dates, the cancel and its outcome.
 */

type RegistryHold = components["schemas"]["RegistryHoldInfo"] | null;

/** lifecycle.md, «Тексты для пользователя»: no word about deletion — the outcome is not known yet. */
export const HOLD_TEXT: Readonly<Record<DeletingEntity, string>> = {
  project: "Проект временно недоступен: после восстановления системы из резервной копии его состояние проверяет оператор. Пока идёт проверка, отчёты и настройки проекта закрыты, а новые события сайта не принимаются. Делать ничего не нужно; решение — в течение 24 часов",
  organization: "Организация временно недоступна: после восстановления системы из резервной копии её состояние проверяет оператор. Пока идёт проверка, проекты организации закрыты, а новые события их сайтов не принимаются. Делать ничего не нужно; решение — в течение 24 часов",
};

export type LifecycleScreenKind = "hold" | "deleting";

/** The hold screen alone, for a screen that already knows `registry_hold` from its entity (4-13 S7) and so needs no 409 first. */
export function HoldNotice({ entity }: { readonly entity: DeletingEntity }) {
  return <div className={panelClass}><p role="status">{HOLD_TEXT[entity]}.</p></div>;
}

/** A re-read entity with `registry_hold` is on hold; anything else answered 409, so it is being deleted. */
export function lifecycleScreenOf(entity: { readonly registry_hold: RegistryHold } | undefined): LifecycleScreenKind {
  return entity?.registry_hold ? "hold" : "deleting";
}

interface LifecycleSignal {
  readonly reportDeleting: (entity: DeletingEntity) => void;
}

const LifecycleContext = createContext<LifecycleSignal | null>(null);

/** Called by a report block with its classified failure; a 409 of the entity closes the gate. */
export function useReportDeleting(failure: ReportFailure | null): void {
  const gate = use(LifecycleContext);
  const entity = failure?.kind === "deleting" ? failure.entity : null;
  useEffect(() => {
    if (entity !== null) gate?.reportDeleting(entity);
  }, [gate, entity]);
}

export interface LifecycleGateProps {
  readonly organizationId: string;
  /** Null on organization screens: a project 409 there belongs to one block, not to the screen. */
  readonly projectId: string | null;
  readonly children: ReactNode;
}

interface Latch {
  readonly scopeKey: string;
  readonly entity: DeletingEntity;
}

export function LifecycleGate({ organizationId, projectId, children }: LifecycleGateProps) {
  const scopeKey = `${organizationId}/${projectId ?? ""}`;
  const [latch, setLatch] = useState<Latch | null>(null);
  const signal = useMemo<LifecycleSignal>(() => ({
    reportDeleting: (entity) => {
      if (entity === "project" && projectId === null) return;
      // The first 409 of a scope wins: its blocks are unmounted, so they cannot refetch and loop.
      setLatch((current) => (current?.scopeKey === scopeKey ? current : { scopeKey, entity }));
    },
  }), [scopeKey, projectId]);
  const entity = latch?.scopeKey === scopeKey ? latch.entity : null;
  if (entity !== null) return <LifecycleScreen organizationId={organizationId} projectId={entity === "project" ? projectId : null} entity={entity} />;
  return <LifecycleContext value={signal}>{children}</LifecycleContext>;
}

/**
 * Drops every cached answer of the project (all environments) or of the whole
 * organization: no report of a deleted or held entity stays readable.
 */
function useDropCachedData(organizationId: string, projectId: string | null): void {
  const queryClient = useQueryClient();
  useEffect(() => {
    const queryKey = projectId === null ? queryKeys.organization(organizationId) : queryKeys.project(organizationId, projectId);
    void queryClient.cancelQueries({ queryKey });
    queryClient.removeQueries({ queryKey });
  }, [queryClient, organizationId, projectId]);
}

type EntityRead =
  | { readonly status: "pending" }
  | { readonly status: "error"; readonly retry: () => void }
  | { readonly status: "ready"; readonly screen: LifecycleScreenKind };

interface ReadResult<T> {
  readonly data: T | undefined;
  readonly isError: boolean;
  readonly isFetching: boolean;
  readonly isFetchedAfterMount: boolean;
  readonly refetch: () => Promise<unknown>;
}

/** Only an answer fetched after the 409 counts: a cached `registry_hold: null` may predate the hold. */
function entityReadOf<T>(query: ReadResult<T>, pick: (data: T) => { readonly registry_hold: RegistryHold } | undefined): EntityRead {
  if (query.isFetching || !query.isFetchedAfterMount) return { status: "pending" };
  if (query.isError || query.data === undefined) return { status: "error", retry: () => void query.refetch() };
  return { status: "ready", screen: lifecycleScreenOf(pick(query.data)) };
}

const panelClass = "flex flex-col gap-2 rounded-card border border-border bg-surface-raised p-4 text-sm";
const buttonClass = "min-h-11 self-start rounded-control border border-control-border bg-surface px-3";

interface ScreenText {
  readonly checking: string;
  readonly unavailable: string;
  readonly hold: string;
  readonly deleting: string;
  readonly deletingDetail: string;
  readonly deletion: DeletionTarget;
  /** Where the user goes on from the deletion screen: a page that still answers for this entity. */
  readonly nextLabel: string;
  readonly nextHref: string;
}

function EntityScreen({ read, text }: { readonly read: EntityRead; readonly text: ScreenText }) {
  switch (read.status) {
    case "pending":
      return <LoadingBlock label={text.checking} />;
    case "error":
      return <div className={panelClass}>
        <p role="alert" className="font-semibold">{text.unavailable}</p>
        <button type="button" onClick={read.retry} className={buttonClass}>Повторить</button>
      </div>;
    case "ready":
      if (read.screen === "hold") return <div className={panelClass}><p role="status">{text.hold}.</p></div>;
      return <section aria-labelledby="lifecycle-title" className={panelClass}>
        <h2 id="lifecycle-title" className="text-base font-semibold">{text.deleting}</h2>
        <p>{text.deletingDetail}</p>
        {/* Rendered only now, after the entity's cached data was dropped on mount: its own read is not dropped with it. */}
        <DeletionPanel target={text.deletion} />
        <a href={text.nextHref} className="self-start underline underline-offset-4">{text.nextLabel}</a>
      </section>;
  }
}

function ProjectLifecycleScreen({ organizationId, projectId }: { readonly organizationId: string; readonly projectId: string }) {
  const { api, epoch } = useServices();
  useDropCachedData(organizationId, projectId);
  const query = useQuery({
    queryKey: queryKeys.projects(organizationId),
    refetchOnMount: "always",
    queryFn: guardEpoch(epoch, async (signal) => unwrap(await api.GET("/v1/orgs/{org_id}/projects", { params: { path: { org_id: organizationId } }, signal }))),
  });
  const read = entityReadOf(query, (list) => list.items.find((project) => project.id === projectId));
  return <EntityScreen read={read} text={{
    checking: "Проверяем состояние проекта",
    unavailable: "Проект сейчас недоступен",
    hold: HOLD_TEXT.project,
    deleting: "Проект удаляется",
    deletingDetail: "Отчёты и данные проекта недоступны.",
    deletion: { type: "project", organizationId, projectId },
    nextLabel: "Настройки проекта",
    nextHref: `/o/${organizationId}/p/${projectId}/settings`,
  }} />;
}

function OrganizationLifecycleScreen({ organizationId }: { readonly organizationId: string }) {
  const { api } = useServices();
  useDropCachedData(organizationId, null);
  // `OrganizationSummary.registry_hold` comes with the session; `getOrganization` answers 409 under hold.
  const query = useQuery({ ...sessionQueryOptions(api), refetchOnMount: "always" });
  const read = entityReadOf(query, (session) => session.organizations.find((organization) => organization.id === organizationId));
  return <EntityScreen read={read} text={{
    checking: "Проверяем состояние организации",
    unavailable: "Организация сейчас недоступна",
    hold: HOLD_TEXT.organization,
    deleting: "Организация удаляется",
    deletingDetail: "Проекты и отчёты организации недоступны.",
    deletion: { type: "organization", organizationId },
    // Every page of the organization answers 409 now, its settings too: «/» opens another organization or offers a new one.
    nextLabel: "К выбору организации",
    nextHref: "/",
  }} />;
}

function LifecycleScreen({ organizationId, projectId, entity }: { readonly organizationId: string; readonly projectId: string | null; readonly entity: DeletingEntity }) {
  return entity === "project" && projectId !== null
    ? <ProjectLifecycleScreen organizationId={organizationId} projectId={projectId} />
    : <OrganizationLifecycleScreen organizationId={organizationId} />;
}
