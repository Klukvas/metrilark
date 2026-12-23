import { SlowLoadHint } from "@/components/reports/slow-load-hint";
import { waitText } from "@/lib/actions/wait-text";
import { ApiError } from "@/lib/api/errors";

/**
 * Shared loading and error states (plan, «Адаптивность и состояния»): a
 * steady skeleton while loading, and errors that never look like zero data.
 */

export function LoadingBlock({ label, runKey }: { readonly label: string; readonly runKey?: string }) {
  return (
    <div className="flex min-w-0 flex-col gap-2">
      <div role="status" aria-busy="true" aria-label={label} className="flex flex-col gap-2">
        <div className="h-4 w-1/3 animate-pulse rounded bg-surface-raised" />
        <div className="h-24 animate-pulse rounded-card bg-surface-raised" />
      </div>
      <SlowLoadHint {...(runKey === undefined ? {} : { runKey })} />
    </div>
  );
}

type ErrorContext = "reports" | "general";

function errorText(error: unknown, context: ErrorContext, notFoundText: string): string {
  if (error instanceof ApiError) {
    if (error.status === 503 || error.code === "temporarily_unavailable") return context === "general" ? "Сервис временно недоступен" : "Отчёты временно недоступны.";
    switch (error.code) {
      case "not_member":
        return "Нет доступа к этой организации.";
      case "insufficient_role":
        return context === "general" ? "Недостаточно прав" : "У вашей роли нет доступа к этому разделу.";
      case "not_found":
        return notFoundText;
      case "project_deleting":
        return "Проект удаляется, данные недоступны.";
      case "rate_limited":
        return context === "general" ? `Слишком много запросов. Повторите через ${waitText(Math.ceil(error.retryAfterMs / 1_000))}.` : "Слишком много запросов. Повторите через минуту.";
      default:
        return "Не удалось загрузить данные.";
    }
  }
  return "Не удалось загрузить данные.";
}

const PROJECT_NOT_FOUND = "Проект не найден в этой организации.";

/** 403 `not_member`: the organization is deleted or the person left it. Nothing a repeat can change. */
export const isNoAccessError = (error: unknown): boolean => error instanceof ApiError && error.code === "not_member";

/** `notFoundText` names what a 404 means on screens that are not about a project. */
export function ErrorBlock({ error, onRetry, context = "reports", notFoundText = PROJECT_NOT_FOUND }: {
  readonly error: unknown; readonly onRetry: () => void; readonly context?: ErrorContext; readonly notFoundText?: string;
}) {
  // A permanent state: no «Повторить».
  if (isNoAccessError(error)) {
    return <p role="status" className="report-panel text-sm">{errorText(error, context, notFoundText)}</p>;
  }
  return (
    <div role="alert" className="flex flex-wrap items-center gap-3 rounded-card border border-danger bg-danger-subtle p-4 text-sm">
      <span>{errorText(error, context, notFoundText)}</span>
      <button type="button" onClick={onRetry} className="min-h-11 rounded-control border border-control-border bg-surface px-3">
        Повторить
      </button>
    </div>
  );
}
