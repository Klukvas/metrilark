import { projectDayState, type ProjectDayState } from "@/lib/reports/portfolio-period";
import type { Metric, Portfolio } from "@/lib/reports/types";
import { formatDay } from "@/lib/time/format";
import type { DateRange } from "@/lib/url/period";

type PortfolioProject = Portfolio["projects"][number];

/** Under the total: one pair of dates, read by every project on its own clock (card 4-02). */
export const PORTFOLIO_DATES_CAPTION = "Каждый проект — за эти даты по своему времени";
/** Beside the total while a project's day is under way or the data is not fully processed. */
export const PORTFOLIO_INCOMPLETE_TEXT = "Итог неполный";

const DAY_STATE_TEXT: Readonly<Record<ProjectDayState, string | null>> = {
  not_started: "Сутки проекта ещё не начались",
  in_progress: "Сутки проекта ещё идут",
  closed: null,
};

/** What a project's row says about its day, or null once the dates are over for it. */
export function dayStateText(state: ProjectDayState): string | null {
  return DAY_STATE_TEXT[state];
}

/** Instead of an error, when a preset's day has not started at any project (finding 4-12 A2-10). */
export function shiftedPeriodText(range: DateRange): string {
  return `У ваших проектов этот день ещё не начался. Показаны предыдущие сутки: ${formatDay(range.from)}`;
}

export interface PortfolioProjectRow {
  readonly project: PortfolioProject;
  readonly dayState: ProjectDayState;
  /** Null while the project's day has not started: its zeros are an empty interval, not a fact. */
  readonly metrics: readonly Metric[] | null;
}

/** One `getPortfolioReport` answer as the S4 screen shows it. */
export interface PortfolioModel {
  readonly report: Portfolio;
  /** The dates the answer is for. */
  readonly range: DateRange;
  /** The preset's own `from` when the API refused it and the previous day was asked instead. */
  readonly shiftedFrom: string | null;
  readonly rows: readonly PortfolioProjectRow[];
  readonly totals: Portfolio["totals"];
  readonly isIncomplete: boolean;
}

/**
 * `now` is the moment the answer describes (its `generated_at`): a project
 * whose day had not started then shows no numbers, however late it is read.
 */
export function portfolioModel(report: Portfolio, shiftedFrom: string | null, now: Date): PortfolioModel {
  const range = { from: report.period.from, to: report.period.to };
  const rows = report.projects.map((project): PortfolioProjectRow => {
    const dayState = projectDayState(project.timezone, range, now);
    return { project, dayState, metrics: dayState === "not_started" ? null : project.metrics };
  });
  const isIncomplete = report.period.is_current_interval_incomplete === true || !report.freshness.is_complete;
  return { report, range, shiftedFrom, rows, totals: report.totals, isIncomplete };
}
