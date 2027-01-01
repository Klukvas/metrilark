"use client";

import Link from "next/link";
import { useId, type ReactNode } from "react";

import { HIT_AREA_CONTROL_CLASS, HitArea } from "@/components/data/hit-area";
import { PeriodCaption } from "@/components/reports/period-caption";
import { PeriodPicker, PeriodSlots } from "@/components/reports/period-picker";
import { useNotice } from "@/components/shell/notice";
import { Switcher, switcherLinkClass } from "@/components/shell/switcher";
import { useProjects } from "@/lib/queries";
import type { ProjectScope } from "@/lib/query/keys";
import type { RangeEstimateParams } from "@/lib/reports/report-queries";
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
  /** False where the screen puts the phone's period caption itself (the overview, next to its title). */
  readonly hasPeriodCaption?: boolean;
}

/** The bar's own period list asks for no range estimate: a screen that needs one passes its `PeriodPicker`. */
const noEstimates = (): readonly RangeEstimateParams[] => [];

/**
 * The always-visible context of a project screen (plan): project,
 * environment, period, comparison and goal in one row (two on a phone). Every change goes through the
 * URL, so Back/Forward restore it.
 */
export function ContextBar({ organizationId, projectId, timezone, state, onChange, periodControl, goalControl, hasCompare = true, hasPeriod = true, hasPeriodCaption = true }: ContextBarProps) {
  const ids = { compare: useId(), environment: useId() };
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
  const hasStrip = hasPeriod || hasCompare || goalControl !== undefined;

  return (
    <div className="flex flex-col gap-2 border-b border-border pb-4">
      <PeriodSlots>
      {/* One row from md up (the compare and goal pair wraps as one group); on a phone two rows, the second scrolling sideways. */}
      <div className="flex min-w-0 flex-col gap-2 md:flex-row md:flex-wrap md:items-center md:gap-x-2">
      <div className="flex min-w-0 flex-nowrap items-center gap-3 md:contents">
      <Switcher
        label="Проект"
        isLabelVisible={false}
        widthClass="min-w-0 flex-1 md:max-w-48 md:flex-none"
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

      <fieldset className="shrink-0">
        <legend className="sr-only">Среда</legend>
        <div className="flex gap-3 md:gap-2">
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
      </div>

      {/* One order on every report: the period, then the comparison, then the goal. A control that does not apply is left out. */}
      {hasStrip ? (
        // The fade at the right edge tells the phone the strip scrolls; the end padding lets the last control leave the fade.
        <div className="relative flex min-w-0 items-center gap-3 overflow-x-auto scroll-px-4 pr-8 [mask-image:linear-gradient(to_right,black_calc(100%-2rem),transparent)] [scrollbar-width:none] md:contents [&::-webkit-scrollbar]:hidden">
          {hasPeriod ? (periodControl ?? <PeriodPicker scope={scope} timezone={timezone} state={state} onChange={onChange} estimates={noEstimates} />) : null}
          {hasCompare || goalControl !== undefined ? <div className="flex shrink-0 items-center gap-3 md:gap-2">
            {hasCompare ? (
              <label htmlFor={ids.compare} className="flex min-h-11 shrink-0 items-center gap-1.5 whitespace-nowrap text-sm">
                <input
                  id={ids.compare}
                  type="checkbox"
                  checked={state.compare === COMPARE_MODES[1]}
                  onChange={(event) => onChange({ ...state, compare: event.target.checked ? "previous_period" : "none" })}
                />
                Сравнить{" "}<span className="sr-only">с прошлым периодом</span>
              </label>
            ) : null}
            {goalControl}
          </div> : null}
        </div>
      ) : null}

      {/* With a period the report's meta line names the zone; a screen without one keeps it here. */}
      {hasPeriod ? null : <p className="text-sm text-text-secondary md:ml-auto">Часовой пояс: {timezone ?? "…"}</p>}
      </div>
      </PeriodSlots>
      {hasPeriod && hasPeriodCaption ? <PeriodCaption period={state.period} timezone={timezone} /> : null}
    </div>
  );
}
