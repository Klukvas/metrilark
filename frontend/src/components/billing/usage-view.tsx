"use client";

import { useId } from "react";

import { DataBlock } from "@/components/reports/data-block";
import type { components } from "@/lib/api/schema.gen";
import { formatCount, utcDateTime, windowText } from "@/lib/billing/billing-format";
import { useUsage } from "@/lib/billing/billing-queries";
import { planDisplayName } from "@/lib/billing/plan-name";

import { QuotaMeter, StopBanners } from "./quota-meter";
import { SubscriptionFacts } from "./subscription-facts";
import { UsageProjects } from "./usage-projects";

/**
 * The usage screen's data (4-05 S3; stage-4-screens.md «Потребление»;
 * metering.md «Экран потребления»): plan, window, included and billable
 * volume, the scale, the counters with accepted and billable apart, staging
 * and diagnostics apart, by project, the counter's time and the overage
 * policy. The shared states come from `DataBlock`; a 500 shows no part of it.
 */

type Usage = components["schemas"]["Usage"];

const NO_WINDOW_TEXT: Partial<Record<Usage["subscription"]["state"], string>> = {
  none: "Пробный период закончился или ещё не начат, подписки нет: квота не действует, новые события не принимаются.",
  canceled: "Подписка закончилась: квота не действует, новые события не принимаются.",
};

export function staleTextOf(usage: Usage): string | null {
  if (!usage.stale) return null;
  return usage.updated_at === null ? "Данные устарели · счётчик ещё не обновлялся" : `Данные устарели · обновлено ${utcDateTime(usage.updated_at)}`;
}

function Freshness({ usage }: { readonly usage: Usage }) {
  if (usage.stale) return null;
  return <p className="text-xs text-text-secondary">{usage.updated_at === null ? "Счётчик ещё не обновлялся" : `Счётчик обновлён ${utcDateTime(usage.updated_at)}`}. Счётчик оперативный; финансовый итог — по закрытым часам.</p>;
}

function PlanSummary({ usage }: { readonly usage: Usage }) {
  const { window, plan } = usage;
  if (window === null || plan === null) {
    return <p className="text-sm">{NO_WINDOW_TEXT[usage.subscription.state] ?? "Окна квоты сейчас нет: новые события не принимаются."} Счётчики ниже — за последнее окно, если оно пришлось на этот месяц.</p>;
  }
  const items = [
    ["Тариф", planDisplayName(plan)],
    ["Период", windowText(window)],
    ["Включено", plan.included_events === null ? "Без квоты" : formatCount(plan.included_events)],
    ["Добавлено к лимиту окна", formatCount(usage.credits)],
  ] as const;
  return <dl className="grid gap-3 text-sm sm:grid-cols-2">
    {items.map(([label, value]) => <div key={label}><dt className="text-xs text-text-secondary">{label}</dt><dd className="tabular-nums">{value}</dd></div>)}
    {plan.stop_point_events === null ? null : <div className="sm:col-span-2">
      <dt className="text-xs text-text-secondary">Если лимит исчерпан</dt><dd>Доплаты нет: новые события не принимаются до смены тарифа или следующего окна.</dd>
    </div>}
  </dl>;
}

function CountList({ title, rows }: { readonly title: string; readonly rows: readonly (readonly [string, number])[] }) {
  const titleId = useId();
  return <section className="report-panel" aria-labelledby={titleId}>
    <h2 id={titleId} className="report-heading">{title}</h2>
    <dl className="flex flex-col gap-2 text-sm">{rows.map(([label, value]) => <div key={label} className="flex flex-wrap justify-between gap-x-4">
      <dt>{label}</dt><dd className="tabular-nums">{formatCount(value)}</dd>
    </div>)}</dl>
  </section>;
}

export function UsageDetails({ usage }: { readonly usage: Usage }) {
  const titleId = useId();
  const { counts, sealed } = usage;
  return <div className="flex flex-col gap-5">
    <section className="report-panel flex flex-col gap-4" aria-labelledby={titleId}>
      <h2 id={titleId} className="report-heading">Квота</h2>
      <SubscriptionFacts facts={usage.subscription} />
      <StopBanners usage={usage} />
      <PlanSummary usage={usage} />
      <QuotaMeter usage={usage} />
      <Freshness usage={usage} />
    </section>
    <div className="grid gap-5 md:grid-cols-2">
      <CountList title="Production" rows={[
        ["Принято", counts.accepted], ["Тарифицируется", counts.billable],
        ["из них серверные события", counts.trusted_billable], ["Боты — не тарифицируются", counts.bot],
      ]} />
      <CountList title="Не тарифицируется" rows={[["Staging", counts.staging], ["Диагностика", counts.diagnostic]]} />
    </div>
    <details className="text-sm text-text-secondary">
      <summary className="min-h-11 cursor-pointer py-2 font-semibold text-text-primary">Как считается</summary>
      <ul className="list-disc space-y-1 pb-2 pl-5">
        <li>«Принято» — все события production, которые приняла система.</li>
        <li>«Тарифицируется» — принятые события, которые идут в счёт квоты; «из них серверные» — часть этого числа. Боты в квоту не входят.</li>
        <li>«Добавлено к лимиту окна» — дополнительный объём, выданный на это окно: он сдвигает точку остановки приёма, но не меняет число принятых событий.</li>
        <li>Staging и диагностические события в квоту не входят.</li>
      </ul>
    </details>
    <p className="text-sm text-text-secondary">
      Итог закрытых часов (финансовый): <span className="tabular-nums text-text-primary">{formatCount(sealed.billable)}</span>
      {sealed.until === null ? "" : ` — по ${utcDateTime(sealed.until)}`}.
    </p>
    <UsageProjects projects={usage.by_project} />
  </div>;
}

export const USAGE_FAILURE_TITLE = "Данные потребления не загружены";

export function UsageView({ organizationId }: { readonly organizationId: string }) {
  const query = useUsage(organizationId);
  return <DataBlock query={query} loading={{ kind: "metrics", label: "Загрузка потребления" }} isEmpty={() => false}
    failureTitle={USAGE_FAILURE_TITLE} staleText={staleTextOf} render={(usage) => <UsageDetails usage={usage} />} />;
}
