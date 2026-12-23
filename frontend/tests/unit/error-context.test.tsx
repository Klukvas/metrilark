import { renderToStaticMarkup } from "react-dom/server";
import { describe, expect, it } from "vitest";

import { ErrorBlock } from "@/components/states";
import { ApiError } from "@/lib/api/errors";

describe.each([undefined, "reports", "general"] as const)("ErrorBlock context %s", (context) => {
  const isGeneral = context === "general";
  const renderError = (error: unknown) => renderToStaticMarkup(<ErrorBlock error={error} onRetry={() => undefined} {...(context === undefined ? {} : { context })} />);

  it.each([
    [503, "temporarily_unavailable"],
    [503, "reports_restoring"],
    [503, "unknown"],
    [500, "temporarily_unavailable"],
  ] as const)("uses the context for unavailable status %s and code %s", (status, code) => {
    expect(renderError(new ApiError(status, code, "Internal dependency details"))).toContain(isGeneral ? "Сервис временно недоступен" : "Отчёты временно недоступны.");
  });

  it("preserves the context's insufficient-role message", () => {
    expect(renderError(new ApiError(403, "insufficient_role", "forbidden"))).toContain(isGeneral ? "Недостаточно прав" : "У вашей роли нет доступа к этому разделу.");
  });

  it("preserves the report rate limit message and shows Retry-After seconds in general screens", () => {
    expect(renderError(new ApiError(429, "rate_limited", "rate limited", { retryAfterMs: 1_501 }))).toContain(isGeneral ? "Слишком много запросов. Повторите через 2 с." : "Слишком много запросов. Повторите через минуту.");
  });

  it("a long Retry-After in general screens is minutes or hours, not seconds", () => {
    expect(renderError(new ApiError(429, "rate_limited", "rate limited", { retryAfterMs: 120_000 }))).toContain(isGeneral ? "Слишком много запросов. Повторите через 2 мин." : "Слишком много запросов. Повторите через минуту.");
    expect(renderError(new ApiError(429, "rate_limited", "rate limited", { retryAfterMs: 3_600_000 }))).toContain(isGeneral ? "Слишком много запросов. Повторите через 1 ч 00 мин." : "Слишком много запросов. Повторите через минуту.");
  });

  it.each([
    [new ApiError(404, "not_found", "internal"), "Проект не найден в этой организации."],
    [new ApiError(409, "project_deleting", "internal"), "Проект удаляется, данные недоступны."],
    [new ApiError(500, "unknown", "internal"), "Не удалось загрузить данные."],
    [new Error("internal"), "Не удалось загрузить данные."],
  ])("keeps other error messages unchanged", (error, message) => {
    const html = renderError(error);
    expect(html).toContain(message);
    expect(html).not.toContain("internal");
  });
});
