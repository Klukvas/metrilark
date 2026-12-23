import type { components } from "@/lib/api/schema.gen";
import { formatCount } from "@/lib/billing/billing-format";
import { quotaScaleOf, stopPercentOf, type QuotaLevel, type QuotaScale } from "@/lib/billing/quota-scale";

/**
 * The quota scale of the usage screen (ADR-0004 п. 11; Q-10, A2-21): the
 * marks and the level come from `quotaScaleOf`, the same rule as admission
 * and the letters. Whether ingestion stopped is read from `stop_state` only:
 * a counter past the stop mark is not a stop until the server says so.
 */

type Usage = components["schemas"]["Usage"];

const LEVEL_TEXT: Readonly<Record<Exclude<QuotaLevel, "none">, string>> = {
  50: "Использована половина включённого объёма.",
  80: "Использовано 80 % включённого объёма.",
  100: "Включённый объём исчерпан.",
};

const percentOf = (value: number, total: number): string => `${Math.min(100, (value * 100) / total)}%`;

export function QuotaMeter({ usage }: { readonly usage: Usage }) {
  const scale = quotaScaleOf(usage);
  if (scale === null) return null;
  const billable = usage.counts.billable;
  return <div className="flex flex-col gap-3">
    <div role="meter" aria-label="Тарифицируемые события" aria-valuemin={0} aria-valuemax={scale.stopMark} aria-valuenow={Math.min(billable, scale.stopMark)}
      aria-valuetext={`${formatCount(billable)} из ${formatCount(scale.stopMark)} до остановки приёма`}
      className="relative h-3 overflow-hidden rounded-control border border-control-border bg-surface-raised">
      <div className="h-full bg-primary" style={{ width: percentOf(billable, scale.stopMark) }} />
      {Object.values(scale.marks).map((mark) => <span key={mark} aria-hidden="true" className="absolute top-0 h-full w-px bg-text-secondary" style={{ left: percentOf(mark, scale.stopMark) }} />)}
    </div>
    <MarkList scale={scale} />
    <LevelBanner scale={scale} />
  </div>;
}

function MarkList({ scale }: { readonly scale: QuotaScale }) {
  const marks = Object.entries(scale.marks).map(([percent, mark]) => [`${percent} %${percent === "100" ? " (включено)" : ""}`, mark] as const);
  return <dl className="grid gap-x-4 gap-y-1 text-sm sm:grid-cols-2">
    {[...marks, [`Остановка приёма (${scale.stopPercent} %)`, scale.stopMark] as const].map(([label, mark]) => <div key={label} className="flex flex-wrap justify-between gap-x-2">
      <dt className="text-text-secondary">{label}</dt><dd className="tabular-nums">{formatCount(mark)}</dd>
    </div>)}
  </dl>;
}

function LevelBanner({ scale }: { readonly scale: QuotaScale }) {
  if (scale.level === "none") return null;
  const stopNote = scale.level === "100" && scale.stopPercent > 100 ? ` Приём остановится на ${scale.stopPercent} % — ${formatCount(scale.stopMark)} событий.` : "";
  return <p role="status" className="rounded-control border border-warning bg-warning-subtle px-3 py-2 text-sm">{LEVEL_TEXT[scale.level]}{stopNote}</p>;
}

/** The stops the server reports (`stop_state`), each with what it covers. */
export function StopBanners({ usage }: { readonly usage: Usage }) {
  const { stop_state: stop, plan } = usage;
  const trustedPercent = plan?.trusted_stop_point_events !== null && plan?.trusted_stop_point_events !== undefined && plan.included_events !== null && plan.included_events > 0
    ? ` (${stopPercentOf(plan.trusted_stop_point_events, plan.included_events)} %)` : "";
  const staging = plan?.staging_limit_events === null || plan?.staging_limit_events === undefined ? "" : ` — ${formatCount(plan.staging_limit_events)} событий`;
  const banners = [
    stop.stopped ? "Приём событий остановлен: достигнута точка остановки тарифа. Новые события не сохраняются до смены тарифа или начала следующего окна." : null,
    stop.trusted_stopped ? `Приём серверных событий остановлен: достигнута их точка остановки${trustedPercent}.` : null,
    stop.staging_stopped ? `Приём staging остановлен: исчерпан лимит staging${staging}.` : null,
  ].filter((text): text is string => text !== null);
  if (banners.length === 0) return null;
  return <div className="flex flex-col gap-2">{banners.map((text) => <p key={text} role="alert" className="rounded-control border border-danger bg-danger-subtle px-3 py-2 text-sm">{text}</p>)}</div>;
}
