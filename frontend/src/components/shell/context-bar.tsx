"use client";

import Link from "next/link";
import { useId, useState, type ReactNode } from "react";

import { HIT_AREA_CONTROL_CLASS, HitArea } from "@/components/data/hit-area";
import { PERIOD_PRESET_LABELS as PERIOD_LABELS } from "@/components/reports/period-choices";
import { PeriodPicker } from "@/components/reports/period-picker";
import { useNotice } from "@/components/shell/notice";
import { Switcher, switcherLinkClass } from "@/components/shell/switcher";
import { useProjects } from "@/lib/queries";
import type { ProjectScope } from "@/lib/query/keys";
import type { RangeEstimateParams } from "@/lib/reports/report-queries";
import { formatDayRange, formatShortDayRange } from "@/lib/time/format";
import {
  carryOverToProject,
  COMPARE_MODES,
  ENVIRONMENTS,
  PROJECT_DEFAULT_PERIOD,
  serializeReportState,
  type ReportState,
} from "@/lib/url/report-state";

const ENVIRONMENT_LABELS = { production: "Production", staging: "Staging" } as const;

interface ContextBarProps {
  readonly organizationId: string;
  readonly projectId: string;
  readonly timezone: string | null;
  readonly state: ReportState;
  readonly onChange: (next: ReportState) => void;
  /** A period control of the screen (`PeriodPicker`) in place of the preset list. */
  readonly periodControl?: ReactNode;
  /** A control of the screen after the period, e.g. the overview's goal (`GoalPicker`). */
  readonly goalControl?: ReactNode;
  /** False on a report without a comparison (a funnel): the checkbox would change nothing there. */
  readonly hasCompare?: boolean;
  /** False on a screen with no report period, e.g. the connection screen and its own 24 hours (QA 4-03). */
  readonly hasPeriod?: boolean;
}

/** The bar's own period list asks for no range estimate: a screen that needs one passes its `PeriodPicker`. */
const noEstimates = (): readonly RangeEstimateParams[] => [];

/**
 * The always-visible context of a project screen (plan): project,
 * environment, period, comparison and timezone. Every change goes through the
 * URL, so Back/Forward restore it.
 */
export function ContextBar({ organizationId, projectId, timezone, state, onChange, periodControl, goalControl, hasCompare = true, hasPeriod = true }: ContextBarProps) {
  const ids = { period: useId(), compare: useId(), environment: useId(), panel: useId() };
  const [isOpen, setIsOpen] = useState(false);
  const scope: ProjectScope = { organizationId, projectId, environment: state.environment };
  const notify = useNotice();
  const projects = useProjects(organizationId);
  const items = projects.data?.items ?? [];
  const { state: carried, droppedFilters } = carryOverToProject(state);
  // The links open another project's overview, which has the project default period.
  const carriedQuery = serializeReportState(carried, { defaultPeriod: PROJECT_DEFAULT_PERIOD }).toString();
  const fullQuery = serializeReportState(state, { defaultPeriod: PROJECT_DEFAULT_PERIOD }).toString();
  // The current project keeps every filter; other projects lose property ones.
  const queryFor = (id: string) => (id === projectId ? fullQuery : carriedQuery);

  // A report screen folds its controls into one line on a phone, so the data starts on the first screen.
  const isCollapsible = hasPeriod;
  const summaryParts = (periodText: string) => [
    periodText,
    ENVIRONMENT_LABELS[state.environment],
    hasCompare && state.compare === COMPARE_MODES[1] ? "сравнение" : null,
  ].filter((part) => part !== null).join(" · ");
  const fullSummary = summaryParts(state.period.kind === "preset" ? PERIOD_LABELS[state.period.preset] : formatDayRange(state.period.from, state.period.to));
  const summary = summaryParts(state.period.kind === "preset" ? PERIOD_LABELS[state.period.preset] : formatShortDayRange(state.period.from, state.period.to));

  return (
    <div className="flex flex-col gap-2 border-b border-border pb-4">
      {isCollapsible ? <button type="button" aria-expanded={isOpen} aria-controls={ids.panel} onClick={() => setIsOpen(!isOpen)}
        className="flex min-h-11 items-center justify-between gap-2 rounded-control border border-control-border bg-surface px-3 text-left text-sm md:hidden">
        <span className="min-w-0 truncate"><span className="sr-only">Параметры отчёта: {fullSummary}</span><span aria-hidden="true">{summary}</span></span>
        <span aria-hidden="true">{isOpen ? "▴" : "▾"}</span>
      </button> : null}
      <div id={ids.panel} className={`${isCollapsible && !isOpen ? "hidden md:flex" : "flex"} flex-col gap-4`}>
      <div className="flex flex-wrap items-end gap-x-4 gap-y-2">
      <Switcher
        label="Проект"
        currentLabel={items.find((project) => project.id === projectId)?.name ?? "Загрузка…"}
        items={items.map((project) => ({
          id: project.id,
          label: project.name,
          href: `/o/${organizationId}/p/${project.id}/overview${queryFor(project.id) === "" ? "" : `?${queryFor(project.id)}`}`,
        }))}
        renderLink={(item, close) => (
          <Link
            href={item.href}
            aria-current={item.id === projectId ? "page" : undefined}
            className={switcherLinkClass(item.id === projectId)}
            onClick={() => {
              close();
              if (item.id !== projectId && droppedFilters.length > 0) {
                notify(`Фильтры по свойствам прежнего проекта сброшены: ${droppedFilters.length}.`);
              }
            }}
          >
            {item.label}
          </Link>
        )}
      />

      <fieldset className="flex flex-col gap-1">
        <legend className="pb-1 text-xs text-text-secondary">Среда</legend>
        <div className="flex gap-3">
          {ENVIRONMENTS.map((environment) => (
            <label key={environment} className="flex min-h-11 items-center gap-1.5 text-sm">
              <span className="relative inline-flex">
                <input
                  id={`${ids.environment}-${environment}`}
                  type="radio"
                  name="environment"
                  value={environment}
                  checked={state.environment === environment}
                  onChange={() => onChange({ ...state, environment })}
                  className={HIT_AREA_CONTROL_CLASS}
                />
                <HitArea controlId={`${ids.environment}-${environment}`} />
              </span>
              {ENVIRONMENT_LABELS[environment]}
            </label>
          ))}
        </div>
      </fieldset>

      <p className="pb-2.5 text-sm text-text-secondary md:ml-auto">Часовой пояс: {timezone ?? "…"}</p>
      </div>

      {/* One order on every report: the period, then the comparison, then the goal. A control that does not apply is left out. */}
      {hasPeriod || hasCompare || goalControl !== undefined ? (
        <div className="flex flex-wrap items-start gap-x-6 gap-y-1">
          {hasPeriod ? <div className="w-full min-w-0">{periodControl ?? <PeriodPicker scope={scope} timezone={timezone} state={state} onChange={onChange} estimates={noEstimates} />}</div> : null}
          {hasCompare ? (
            <label htmlFor={ids.compare} className="flex min-h-11 items-center gap-1.5 text-sm">
              <input
                id={ids.compare}
                type="checkbox"
                checked={state.compare === COMPARE_MODES[1]}
                onChange={(event) => onChange({ ...state, compare: event.target.checked ? "previous_period" : "none" })}
              />
              Сравнить с прошлым периодом
            </label>
          ) : null}
          {goalControl}
        </div>
      ) : null}
      </div>
    </div>
  );
}
