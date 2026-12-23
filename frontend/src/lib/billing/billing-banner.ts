import type { components } from "@/lib/api/schema.gen";
import { utcDateTime } from "@/lib/billing/billing-format";

/**
 * When the whole organization must be told about its billing, on every page
 * (UI audit 5-04, B3). Only what `getUsage` already says to every member
 * (`Usage.subscription`, `Usage.stop_state`; ADR-0004 п. 2а):
 * - intake that has stopped (`ingest_allowed` false) speaks in ANY state but
 *   `internal`, `pending` included: a live checkout is shown as `pending` and
 *   masks the stored state, so it must not hide stopped intake;
 * - a payment that failed while events are still accepted (`past_due`, up to
 *   14 days): intake continues until `ingest_stops_at`. Under `pending` the
 *   stored state is masked, and `ingest_stops_at` could as well be the end of
 *   a trial, so `pending` with intake allowed says nothing;
 * - intake stopped by the plan's stop point (`stop_state.stopped`): checked
 *   before the state-specific branches, because a failed payment or a live
 *   checkout does not make a used-up volume accept events; the state's own
 *   line is added to it. A `pending` that masks a failed payment is told apart
 *   by `past_due_since`.
 * Only the owner manages billing, so the others are told whom to ask.
 * There is no way to pay inside the product until a payment provider is
 * chosen, so the action only leads to the page that says what can be done.
 */

type Usage = components["schemas"]["Usage"];
type SubscriptionFacts = Usage["subscription"];

export type BillingBannerKind = "payment_failed" | "intake_stopped" | "quota_stopped";

export interface BillingBannerModel {
  readonly kind: BillingBannerKind;
  readonly title: string;
  /** What happened and what has stopped or will stop, with the date when the API gives one. */
  readonly facts: string;
  /** What to do, said to an owner. */
  readonly ownerStep: string;
  /** What to do, said to anyone else. */
  readonly memberStep: string;
  /** The link's text for an owner. */
  readonly actionLabel: string;
  /** Stopped intake is announced at once; a payment that still leaves time is announced politely. */
  readonly isUrgent: boolean;
  /** Without a project nothing is ingested, so «no subscription» is not news: the banner needs one to speak. */
  readonly needsProject: boolean;
}

export const MEMBER_STEP_TEXT = "Сообщите владельцу организации: оплатой управляет он.";
export const PAYMENT_DETAILS_LABEL = "Подробнее об оплате";
export const CHOOSE_PLAN_LABEL = "Выбрать тариф";
const CHOOSE_PLAN_STEP = "Выберите тариф, чтобы приём событий возобновился.";
const PAYMENT_DETAILS_STEP = "Что можно сделать сейчас, написано на странице оплаты.";
const NOT_SAVED = "Новые события не сохраняются.";
export const CONTINUE_PAYMENT_LABEL = "Продолжить оплату";
const FINISH_PAYMENT_STEP = "Завершите оплату, чтобы приём событий возобновился.";

const stoppedSince = (facts: SubscriptionFacts): string => (facts.ingest_stops_at ? ` Приём остановлен ${utcDateTime(facts.ingest_stops_at)}.` : "");

function paymentFailed(facts: SubscriptionFacts): BillingBannerModel {
  const deadline = facts.ingest_stops_at ? `до ${utcDateTime(facts.ingest_stops_at)}` : "в ближайшие дни";
  return {
    kind: "payment_failed", title: "Платёж не прошёл",
    facts: `Если оплата не поступит ${deadline}, приём событий остановится. До этого события принимаются.`,
    ownerStep: PAYMENT_DETAILS_STEP, memberStep: MEMBER_STEP_TEXT, actionLabel: PAYMENT_DETAILS_LABEL, isUrgent: false, needsProject: false,
  };
}

function intakeStopped(facts: SubscriptionFacts): BillingBannerModel {
  const base = { kind: "intake_stopped", isUrgent: true, memberStep: MEMBER_STEP_TEXT } as const;
  const stopped = { ...base, facts: `${NOT_SAVED}${stoppedSince(facts)}`, needsProject: false };
  switch (facts.state) {
    case "past_due":
      return { ...stopped, title: "Платёж не прошёл, приём событий остановлен", ownerStep: PAYMENT_DETAILS_STEP, actionLabel: PAYMENT_DETAILS_LABEL };
    case "canceled":
      return { ...stopped, title: "Подписка закончилась, приём событий остановлен", ownerStep: CHOOSE_PLAN_STEP, actionLabel: CHOOSE_PLAN_LABEL };
    case "none":
      // `ingest_stops_at` on `none` is the end of a trial that has been used.
      return facts.ingest_stops_at
        ? { ...stopped, title: "Пробный период закончился, приём событий остановлен", ownerStep: CHOOSE_PLAN_STEP, actionLabel: CHOOSE_PLAN_LABEL, needsProject: true }
        : { ...stopped, title: "Приём событий остановлен", facts: `Пробного периода и подписки нет. ${NOT_SAVED}`, ownerStep: CHOOSE_PLAN_STEP, actionLabel: CHOOSE_PLAN_LABEL, needsProject: true };
    case "pending":
      return { ...stopped, title: "Приём событий остановлен", facts: `Оплата ещё не завершена. ${NOT_SAVED}`, ownerStep: FINISH_PAYMENT_STEP, actionLabel: CONTINUE_PAYMENT_LABEL };
    default:
      return { ...stopped, title: "Приём событий остановлен", ownerStep: PAYMENT_DETAILS_STEP, actionLabel: PAYMENT_DETAILS_LABEL };
  }
}

function quotaStopped(usage: Usage): BillingBannerModel {
  const until = usage.window?.kind === "calendar_month" ? " до начала следующего месяца (UTC) или до" : " до";
  const base = {
    kind: "quota_stopped", title: "Приём событий остановлен: исчерпан объём тарифа",
    facts: `Новые события не сохраняются${until} смены тарифа.`,
    ownerStep: "Выберите тариф с большим объёмом.", memberStep: MEMBER_STEP_TEXT, actionLabel: CHOOSE_PLAN_LABEL, isUrgent: true, needsProject: false,
  } as const;
  switch (usage.subscription.state) {
    case "past_due":
      return { ...base, facts: `${base.facts} Платёж тоже не прошёл.`, ownerStep: PAYMENT_DETAILS_STEP, actionLabel: PAYMENT_DETAILS_LABEL };
    case "pending":
      return { ...base, facts: `${base.facts} Оплата ещё не завершена.`, ownerStep: "Завершите оплату выбранного тарифа.", actionLabel: CONTINUE_PAYMENT_LABEL };
    default:
      return base;
  }
}

/** A live checkout hides `past_due` in `state`; its `past_due_since` does not hide. */
const isMaskedPastDue = (facts: SubscriptionFacts): boolean => facts.state === "pending" && facts.past_due_since !== null && facts.past_due_since !== undefined;

export function billingBannerOf(usage: Usage): BillingBannerModel | null {
  const facts = usage.subscription;
  if (facts.state === "internal") return null;
  if (!facts.ingest_allowed) return intakeStopped(facts);
  if (usage.stop_state.stopped) return quotaStopped(usage);
  if (facts.state === "past_due" || isMaskedPastDue(facts)) return paymentFailed(facts);
  return null;
}
