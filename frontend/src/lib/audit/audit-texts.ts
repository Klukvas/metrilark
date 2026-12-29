import type { components } from "@/lib/api/schema.gen";
import { formatDateTime } from "@/lib/time/format";

/**
 * What the audit journal says (4-13 S5). The tables are closed over the
 * contract's enums: a new action, target type or detail value breaks the
 * typecheck here instead of showing a raw code (R8). Times are UTC and say
 * so — the journal belongs to the organization, not to one project's zone.
 */

type Schemas = components["schemas"];
type AuditEvent = Schemas["AuditEvent"];
export type AuditAction = Schemas["AuditAction"];
export type AuditTargetType = AuditEvent["target"]["type"];
export type AuditDetails = Schemas["AuditDetails"];

export const AUDIT_ACTION_LABELS = {
  "member.invited": "Приглашён участник",
  "invitation.resent": "Приглашение отправлено повторно",
  "invitation.revoked": "Приглашение отозвано",
  "invitation.accepted": "Приглашение принято",
  "member.role_changed": "Изменена роль участника",
  "member.removed": "Участник покинул организацию",
  "ownership.transferred": "Владение организацией передано",
  "organization.created": "Организация создана",
  "organization.renamed": "Организация переименована",
  "project.created": "Проект создан",
  "project.updated": "Проект изменён",
  "project.settings_updated": "Изменены настройки проекта",
  "environment.hostname_filter_changed": "Изменён фильтр хостов окружения",
  "key.created": "Создан серверный ключ",
  "key.revoked": "Серверный ключ отозван",
  "read_token.created": "Создан токен чтения",
  "read_token.revoked": "Токен чтения отозван",
  "public_id.rotated": "Публичный идентификатор заменён",
  "export.requested": "Запущен экспорт",
  "export.downloaded": "Экспорт скачан",
  "project.deletion_requested": "Запрошено удаление проекта",
  "project.deletion_cancelled": "Удаление проекта отменено",
  "project.deletion_fenced": "Окно отмены удаления проекта истекло",
  "project.deleted": "Проект удалён",
  "organization.deletion_requested": "Запрошено удаление организации",
  "organization.deletion_cancelled": "Удаление организации отменено",
  "organization.deletion_fenced": "Окно отмены удаления организации истекло",
  "organization.deleted": "Организация удалена",
  "organization.data_kept": "Данные организации сохранены",
  "organization.auto_deletion_scheduled": "Запланировано автоматическое удаление организации",
  "property.deletion_requested": "Запрошено удаление данных ключей свойств",
  "property.purged": "Данные ключей свойств удалены",
  "subscription.state_changed": "Изменилось состояние подписки",
  "subscription.plan_changed": "Тариф изменён",
  "subscription.cancel_scheduled": "Подписка отменена с конца периода",
  "subscription.resumed": "Подписка возобновлена",
  "usage.credit_granted": "Начислены события",
  "operator.break_glass_deletion": "Оператор удалил данные по письменному запросу владельца",
  "operator.deletion_cancelled": "Оператор отменил удаление",
  "operator.owner_assigned": "Оператор назначил владельца",
} as const satisfies Record<AuditAction, string>;

/** Said for an action or object the contract adds later, never an empty line. */
export const UNKNOWN_ACTION_LABEL = "Другое действие";
export const UNKNOWN_TARGET_LABEL = "Другой объект";

function labelOrFallback(labels: Readonly<Record<string, string>>, key: string, fallback: string): string {
  return Object.hasOwn(labels, key) ? labels[key] ?? fallback : fallback;
}

export const AUDIT_TARGET_LABELS = {
  organization: "Организация",
  project: "Проект",
  environment: "Окружение",
  backend_key: "Серверный ключ",
  api_read_token: "Токен чтения",
  user: "Участник",
  invitation: "Приглашение",
  subscription: "Подписка",
  export: "Экспорт",
  deletion: "Удаление",
  property_deletion: "Удаление данных ключей свойств",
} as const satisfies Record<AuditTargetType, string>;

export const auditActionLabel = (action: string): string => labelOrFallback(AUDIT_ACTION_LABELS, action, UNKNOWN_ACTION_LABEL);
export const auditTargetLabel = (type: string): string => labelOrFallback(AUDIT_TARGET_LABELS, type, UNKNOWN_TARGET_LABEL);

export const MEMBER_REMOVAL_REASONS = {
  removed: "Исключён из организации",
  left: "Вышел сам",
  account_deleted: "Удалил аккаунт",
} as const satisfies Record<NonNullable<AuditDetails["reason"]>, string>;

/** `fields` of `project.updated` and `project.settings_updated`: names only, never the values. */
const CHANGED_FIELD_LABELS: Readonly<Record<string, string>> = {
  name: "название",
  timezone: "часовой пояс",
  primary_goal_id: "основная цель",
  domains: "домены",
  path_templates: "шаблоны путей",
  property_policy: "режим ключей свойств",
  property_denylist: "запрещённые ключи",
  property_allowlist: "разрешённые ключи",
};
const OTHER_FIELD_LABEL = "другие настройки";

export const PROPERTY_POLICY_LABELS = {
  open: "Принимаются все ключи",
  allowlist: "Только разрешённые ключи",
} as const satisfies Record<NonNullable<AuditDetails["property_policy"]>, string>;

export const SUBSCRIPTION_CHANGE_SOURCES = {
  webhook: "Уведомление платёжного провайдера",
  reconcile: "Сверка с платёжным провайдером",
  operator: "Оператор Metrilark",
} as const satisfies Record<NonNullable<AuditDetails["source"]>, string>;

export const KEY_SCOPE_LABELS = {
  "ingest:write": "Отправка событий",
} as const satisfies Record<NonNullable<AuditDetails["scopes"]>[number], string>;

export const ENVIRONMENT_LABELS = { production: "Production", staging: "Staging" } as const satisfies Record<Schemas["EnvironmentName"], string>;

export const NO_EXPIRY_LABEL = "Бессрочно";
export const NO_PLAN_LABEL = "Без тарифа";

/** An unknown field name is said in words too: the journal never shows a raw key (R8). */
export function changedFieldsText(fields: readonly string[]): string {
  const labels = fields.map((field) => CHANGED_FIELD_LABELS[field] ?? OTHER_FIELD_LABEL);
  const text = [...new Set(labels)].join(", ");
  return text.charAt(0).toUpperCase() + text.slice(1);
}

const countFormat = new Intl.NumberFormat("ru-RU", { maximumFractionDigits: 0 });

export const auditDateTime = (value: string): string => formatDateTime(value, "UTC", { withZone: true });
export const auditCount = (value: number): string => countFormat.format(value);
