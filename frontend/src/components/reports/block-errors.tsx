import { classifyBlockFailure, type BlockFailure, type ReportBlockName } from "@/lib/reports/report-failure";
import type { Report } from "@/lib/reports/types";

/**
 * «Частичная ошибка» (stage-4-screens.md): a block listed in `ReportEnvelope.errors[]`
 * gets its own notice and retry, and every other block of the 200 stays visible.
 */

export const BLOCK_LABELS: Readonly<Record<ReportBlockName, string>> = {
  metrics: "Показатели",
  comparison: "Сравнение с прошлым периодом",
  timeseries: "Динамика",
  breakdown: "Разбивка",
  goals: "Цели",
  funnel: "Воронка",
};

type BlockLabels = Readonly<Partial<Record<ReportBlockName, string>>>;

const blockLabel = (block: ReportBlockName | null, labels: BlockLabels): string => block === null ? "Часть отчёта" : labels[block] ?? BLOCK_LABELS[block];

function blockText({ block, reason }: BlockFailure, label: string): string {
  switch (reason) {
    case "temporary":
      return `${label}: данные временно недоступны.`;
    case "period_not_retained":
      return `${label}: данные за этот период не хранятся.`;
    case "server_error":
      return `${label}: не посчитано из-за ошибки сервера.`;
    case "side_unavailable":
      // A comparison side the server could not compute (decision 4-01 S0): the primary side stays useful.
      return block === "comparison" ? `${label}: сторона недоступна.` : `${label}: блок недоступен.`;
  }
}

export interface BlockErrorsProps {
  readonly report: Report;
  readonly onRetry: () => void;
  readonly isRetrying: boolean;
  /** Screen-specific names, e.g. «Страницы» for the overview's breakdown. */
  readonly labels?: BlockLabels;
}

export function BlockErrors({ report, onRetry, isRetrying, labels = {} }: BlockErrorsProps) {
  const failures = (report.errors ?? []).map(classifyBlockFailure);
  if (failures.length === 0) return null;
  // Several blocks can fail at once: each button names its block, keeping the visible text in the name.
  const buttonText = isRetrying ? "Обновляется…" : "Повторить этот блок";
  return <ul className="flex flex-col gap-2" aria-label="Частичные ошибки отчёта">
    {failures.map((failure, index) => {
      const label = blockLabel(failure.block, labels);
      return <li key={failure.block ?? `block-${index}`} className="flex flex-col gap-2 rounded-control border border-danger bg-danger-subtle p-3 text-sm">
      <p>{blockText(failure, label)}</p>
      {/* Repeating cannot bring back a period the server no longer keeps. */}
      {failure.reason === "period_not_retained" ? null : <button type="button" aria-label={`${buttonText} — ${label}`} disabled={isRetrying} onClick={onRetry} className="min-h-11 self-start rounded-control border border-control-border bg-surface px-3 disabled:opacity-60">{buttonText}</button>}
    </li>;
    })}
  </ul>;
}
