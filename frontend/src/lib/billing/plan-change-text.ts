import type { components } from "@/lib/api/schema.gen";
import { formatMoney, utcDate, utcDateTime } from "@/lib/billing/billing-format";

/**
 * Words of the plan change dialog (4-05 S5): what kind of change, when it
 * takes effect, its fixed consequences and the history depth before and
 * after (`PlanChangePreview`, ADR-0008 п. 1, 2). Pure, so every code of the
 * contract's enum has its text checked by the compiler.
 */

type Schemas = components["schemas"];
type Preview = Schemas["PlanChangePreview"];
type RetentionTerms = Schemas["RetentionTerms"];

export const KIND_TITLE: Readonly<Record<Preview["kind"], string>> = {
  upgrade: "Повышение тарифа",
  downgrade: "Понижение тарифа",
  cancel: "Отмена подписки",
  resume: "Возобновление подписки",
};

export const CONFIRM_LABEL: Readonly<Record<Preview["kind"], string>> = {
  upgrade: "Повысить тариф",
  downgrade: "Понизить тариф",
  cancel: "Отменить подписку",
  resume: "Возобновить подписку",
};

export const CONSEQUENCE_TEXT: Readonly<Record<Preview["consequences"][number], string>> = {
  stop_point_raised_now: "Точка остановки приёма поднимется сразу, в текущем окне квоты.",
  stop_point_lowered_next_window: "Точка остановки приёма станет ниже с начала следующего окна квоты.",
  retention_reduced: "Сроки хранения истории сократятся до сроков без подписки.",
  access_ends_at_period_end: "Подписка закончится в конце оплаченного периода; до этого всё работает как сейчас.",
  data_deleted_after_grace: "Без новой подписки организация будет удалена автоматически не раньше чем через 90 дней после конца периода.",
};

export function effectiveText(preview: Preview): string {
  switch (preview.kind) {
    case "upgrade": case "resume": return `Сразу, ${utcDateTime(preview.effective_at)}`;
    case "downgrade": return `С ${utcDate(preview.effective_at)}, с начала следующего окна квоты`;
    case "cancel": return `Доступ до ${utcDate(preview.effective_at)}`;
  }
}

export const priceText = (preview: Preview): string => (preview.price ? formatMoney(preview.price) : "Цена уточняется");

type WordForms = readonly [one: string, few: string, many: string];

const UNIT_FORMS: Readonly<Record<Schemas["RetentionPeriod"]["unit"], WordForms>> = {
  day: ["день", "дня", "дней"],
  month: ["месяц", "месяца", "месяцев"],
};

function pluralOf(value: number, [one, few, many]: WordForms): string {
  const lastTwo = value % 100;
  const last = value % 10;
  if (lastTwo >= 11 && lastTwo <= 14) return many;
  if (last === 1) return one;
  return last >= 2 && last <= 4 ? few : many;
}

const periodText = ({ value, unit }: Schemas["RetentionPeriod"]): string => `${value} ${pluralOf(value, UNIT_FORMS[unit])}`;

export function retentionTermsText(terms: RetentionTerms): string {
  const aggregates = periodText(terms.aggregates);
  const raw = periodText(terms.raw);
  return aggregates === raw ? aggregates : `сводные данные ${aggregates}, подробные ${raw}`;
}

/** «История: <срок> → <срок> с <даты>», or that it stays as it is. */
export function retentionText(retention: Preview["retention"]): string {
  const current = retentionTermsText(retention.current);
  const after = retentionTermsText(retention.after);
  if (retention.changes_at === null || retention.changes_at === undefined || current === after) return `История хранится как сейчас: ${current}.`;
  // The date ends with «г.», which also ends the sentence.
  return `История: ${current} → ${after} с ${utcDate(retention.changes_at)}`;
}
