import type { components } from "@/lib/api/schema.gen";
import { utcDateTime } from "@/lib/billing/billing-format";

/**
 * The billing state every member may see (`Usage.subscription`, ADR-0004
 * п. 2а): the state, whether ingestion is allowed and the dates when it stops
 * and when an unpaid organization is deleted. Prices and payment dates are
 * not here: they are the owner's (`getSubscription`).
 */

type Schemas = components["schemas"];
type Facts = Schemas["Usage"]["subscription"];

export const SUBSCRIPTION_STATE_TEXT: Readonly<Record<Schemas["SubscriptionState"], string>> = {
  none: "Нет подписки",
  trialing: "Пробный период",
  pending: "Оплата ждёт подтверждения",
  active: "Подписка активна",
  past_due: "Платёж не прошёл",
  canceled: "Подписка закончилась",
  internal: "Служебная организация",
};

function ingestText(facts: Facts): string {
  if (!facts.ingest_allowed) return facts.ingest_stops_at ? `Приём событий остановлен ${utcDateTime(facts.ingest_stops_at)}.` : "Приём событий остановлен.";
  return facts.ingest_stops_at ? `Приём событий разрешён до ${utcDateTime(facts.ingest_stops_at)}.` : "Приём событий разрешён.";
}

export function SubscriptionFacts({ facts }: { readonly facts: Facts }) {
  return <div className="flex flex-col gap-1 text-sm">
    <p className="font-semibold">{SUBSCRIPTION_STATE_TEXT[facts.state]}</p>
    {facts.past_due_since ? <p>Оплата не поступает с {utcDateTime(facts.past_due_since)}.</p> : null}
    <p>{ingestText(facts)}</p>
    {facts.auto_deletion_at ? <p role="status" className="rounded-control border border-warning bg-warning-subtle px-3 py-2">
      Без оплаты организация будет удалена автоматически {utcDateTime(facts.auto_deletion_at)}.
    </p> : null}
  </div>;
}
