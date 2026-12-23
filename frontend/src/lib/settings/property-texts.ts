import type { components } from "@/lib/api/schema.gen";
import { formatDateTime, formatDay, formatDayRange } from "@/lib/time/format";

/**
 * What the property key registry says (4-13 S4). The deletion and hold texts
 * are lifecycle.md («Тексты для пользователя») word for word — a test reads
 * that file and compares — because they promise retention terms; the rest
 * are closed tables over the contract's enums.
 */

type Schemas = components["schemas"];
export type PropertyKeyStatus = Schemas["PropertyKeyInfo"]["status"];
type ValueType = Schemas["PropertyKeyInfo"]["value_types"][number];
export type PropertyDeletionState = Schemas["PropertyDeletion"]["state"];

/** lifecycle.md, «Удаление ключа свойства, диалог». */
export const KEY_BLOCK_TEXT = "Имя ключа в этом проекте будет заблокировано навсегда: новые события с ним не сохраняются";
/** lifecycle.md, «Удаление ключа свойства». */
export const KEY_DELETION_TEXT = "Ключ скрыт из отчётов сразу и будет удалён из аналитического хранилища в течение 48 часов. Готовые экспорты проекта, которые могут содержать его значения, перестают скачиваться сразу и удаляются в течение 48 часов, незавершённые — отменяются. Ранее скачанные экспорты отозвать нельзя. В буфере приёма значения хранятся около 3 суток, в резервных копиях — до 35 дней после удаления из хранилища";
/** lifecycle.md, «Ключ свойства на удержании после восстановления»: no key name, no word of deletion. */
export const KEY_HOLD_TEXT = "После восстановления системы из резервной копии один ключ свойства скрыт из отчётов, экспортов и диагностики до проверки оператором. Данные по нему продолжают собираться. Делать ничего не нужно; решение — в течение 24 часов";

export const MAX_DELETION_KEYS = 20;

export const STATUS_LABELS = {
  allowed: "Разрешён",
  pending_approval: "Ждёт одобрения",
  denied: "Запрещён вручную",
  auto_denied: "Запрещён автоматически: в проекте больше 100 ключей",
  excluded: "Исключён из отчётов: больше 100 000 значений в сутки",
  deleted: "Данные удалены, имя заблокировано",
} as const satisfies Record<PropertyKeyStatus, string>;

export const VALUE_TYPE_LABELS = { string: "строка", number: "число", boolean: "да/нет" } as const satisfies Record<ValueType, string>;

export const FLAG_LABELS = {
  probable_identifier: "Похож на идентификатор: нельзя в фильтрах и шагах воронки",
  high_cardinality: "Много разных значений: больше 10 000 в сутки",
} as const satisfies Record<keyof Schemas["PropertyKeyInfo"]["flags"], string>;

export const DELETION_STATE_LABELS = {
  hidden: "Ключи скрыты из отчётов, удаление начинается",
  purging: "Удаляем из аналитического хранилища",
  verifying: "Проверяем, что данные удалены",
  completed: "Удалено из рабочих хранилищ",
} as const satisfies Record<PropertyDeletionState, string>;

/** The PII rules fold rare names into `(other)`; it is not a key of its own. */
export const removedKeyLabel = (key: string): string => (key === "(other)" ? "другие" : key);

const countFormat = new Intl.NumberFormat("ru-RU", { maximumFractionDigits: 0 });

export const registryDateTime = (value: string): string => formatDateTime(value, "UTC", { withZone: true });
/** `first_seen_on`/`last_seen_on` are calendar dates: formatted as a date in UTC so the day does not move. */
/** First and last day a key was seen: one range, «—» for a missing end. */
export const registryRange = (first: string | null | undefined, last: string | null | undefined): string =>
  first && last ? formatDayRange(first, last) : formatDay(first ?? last);
export const registryCount = (value: number): string => countFormat.format(value);
