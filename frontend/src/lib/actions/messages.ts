import { waitText } from "@/lib/actions/wait-text";
import { ApiError, type ErrorCode } from "@/lib/api/errors";
import type { operations } from "@/lib/api/schema.gen";

export type ActionOperation = keyof operations;

const BILLING_RESTORING = "Оплата временно недоступна: идёт восстановление. Повторите позже.";
const PROVIDER_UNAVAILABLE = "Провайдер оплаты временно недоступен. Повторите позже.";
const PAYMENT_RATE_LIMITED = "Слишком много платёжных действий за час. Повторите позже.";
const PLAN_NOT_ALLOWED = "Этот тариф нельзя выбрать.";
const OWNER_ONLY = "Недостаточно прав: подпиской управляет владелец организации.";
const DELETION_RATE_LIMITED = "Слишком много удалений за сутки. Повторите позже.";
const CANCEL_NOT_RECORDED = "Отмена не завершена: удаление отложено не меньше чем на 72 часа. Повторите отмену.";
const NOT_DELETING = "Удаление уже отменено или не запланировано. Обновите страницу.";

const OPERATION_MESSAGES: Partial<Record<ActionOperation, Partial<Record<ErrorCode, string>>>> = {
  createInvitation: {
    already_exists: "Действующее приглашение на этот адрес уже есть. Его можно отправить повторно.",
    limit_exceeded: "Достигнут лимит: 50 действующих приглашений или 500 участников вместе с приглашениями. Отзовите ненужные приглашения или удалите участников.",
  },
  createOrganization: { limit_exceeded: "Достигнут лимит организаций: до 10 в роли владельца или до 100 участий." },
  createProject: { limit_exceeded: "В организации уже 100 неудалённых проектов. Удалите ненужный проект, чтобы создать новый." },
  createBackendKey: { limit_exceeded: "В этой среде проекта уже 5 активных ключей. Отзовите ненужный ключ." },
  createReadToken: {
    limit_exceeded: "Уже 5 действующих ключей чтения в этой организации. Отзовите ненужный ключ.",
    organization_deleting: "Организация удаляется: новый ключ чтения создать нельзя.",
  },
  revokeReadToken: { organization_deleting: "Организация удаляется: ключи чтения недоступны." },
  resendInvitation: { invalid_state: "Приглашение уже закрыто. Отправьте новое приглашение." },
  revokeInvitation: { invalid_state: "Приглашение уже закрыто. Обновите список приглашений." },
  createGoal: {
    already_exists: "Цель с таким условием уже есть. Выберите её в списке или задайте другое условие.",
    limit_exceeded: "В проекте уже 100 целей. Удалите ненужную цель, чтобы создать новую.",
  },
  createFunnel: { limit_exceeded: "В проекте уже 50 воронок. Удалите ненужную воронку, чтобы создать новую." },
  updateProjectSettings: {
    version_conflict: "Настройки уже изменил кто-то другой. Мы загрузили текущие — проверьте их и сохраните снова.",
    precondition_required: "Не удалось сохранить: неизвестна версия настроек. Обновите страницу и повторите.",
  },
  createDiagnosticToken: {
    rate_limited: "Лимит проверок: 20 в час. Новый токен можно выдать позже.",
    reports_restoring: "Проверка временно недоступна: идёт восстановление. Повторите позже.",
    insufficient_role: "Недостаточно прав: проверку запускает owner или admin.",
  },
  updateProject: { reports_restoring: "Отчёты восстанавливаются после сбоя — часовой пояс пока нельзя сменить. Повторите позже." },
  // 4-05: payment mutations say why they are refused; a restore is not an outage (A2-14).
  createCheckout: {
    validation_failed: PLAN_NOT_ALLOWED,
    billing_restoring: BILLING_RESTORING,
    temporarily_unavailable: PROVIDER_UNAVAILABLE,
    rate_limited: PAYMENT_RATE_LIMITED,
    invalid_state: "Подписка уже оформлена или её оплата ждёт подтверждения. Обновите страницу: смена тарифа — в подписке.",
    insufficient_role: OWNER_ONLY,
  },
  previewPlanChange: {
    billing_restoring: BILLING_RESTORING,
    temporarily_unavailable: "Провайдер оплаты временно недоступен: цену сейчас не получить. Повторите позже.",
    rate_limited: "Слишком много запросов условий за час. Повторите позже.",
    invalid_state: "Это изменение сейчас недоступно: состояние подписки изменилось. Обновите данные.",
    validation_failed: PLAN_NOT_ALLOWED,
    insufficient_role: OWNER_ONLY,
  },
  changePlan: {
    validation_failed: PLAN_NOT_ALLOWED,
    billing_restoring: BILLING_RESTORING,
    temporarily_unavailable: PROVIDER_UNAVAILABLE,
    rate_limited: PAYMENT_RATE_LIMITED,
    invalid_state: "Сейчас это действие недоступно: состояние подписки изменилось. Обновите страницу.",
    insufficient_role: OWNER_ONLY,
  },
  keepOrganizationData: {
    organization_deleting: "Организация уже удаляется. Чтобы сохранить данные, отмените удаление.",
    insufficient_role: OWNER_ONLY,
  },
  requestOrganizationDeletion: { deletion_rate_limited: DELETION_RATE_LIMITED },
  requestProjectDeletion: { deletion_rate_limited: DELETION_RATE_LIMITED },
  // lifecycle.md: a cancel that could not be recorded postpones the deletion; the user repeats it.
  cancelOrganizationDeletion: { temporarily_unavailable: CANCEL_NOT_RECORDED, invalid_lifecycle_state: NOT_DELETING },
  cancelProjectDeletion: { temporarily_unavailable: CANCEL_NOT_RECORDED, invalid_lifecycle_state: NOT_DELETING },
  // 4-13 (contract 4-06): the limit is the organization's, not the user's — say whose jobs hold it.
  createExport: {
    rate_limited: "Лимит экспортов организации: не больше 2 идущих одновременно и 20 за сутки. Повторите позже.",
    payload_too_large: "Запрос экспорта слишком большой. Уберите часть фильтров.",
    range_too_large: "Период экспорта — не длиннее 13 месяцев. Сократите период.",
    history_not_retained: "Данные за начало периода уже не хранятся. Выберите период позже.",
    raw_not_retained: "Подробные данные за начало периода уже не хранятся. Выберите период позже или уберите фильтры.",
    reports_restoring: "Экспорт временно недоступен: отчёты восстанавливаются после сбоя. Повторите позже.",
    temporarily_unavailable: "Экспорт временно недоступен: хранилище файлов заполнено. Повторите через час.",
    filter_not_allowed: "Один из фильтров нельзя использовать в экспорте. Уберите его или заново откройте отчёт.",
  },
  approvePropertyKey: { invalid_state: "Этот ключ уже удалён или его статус изменился. Обновите список ключей." },
  denyPropertyKey: {
    invalid_state: "Этот ключ уже удалён или его статус изменился. Обновите список ключей.",
    insufficient_role: "Недостаточно прав: ключи свойств разрешает и запрещает owner или admin.",
  },
  requestPropertyDeletion: {
    deletion_rate_limited: "Лимит удалений ключей: 10 в сутки на проект. Повторите позже.",
    payload_too_large: "За один раз можно удалить не больше 20 ключей.",
    insufficient_role: "Недостаточно прав: данные ключей удаляет owner или admin.",
  },
};

const FIELD_MESSAGES: Readonly<Record<string, string>> = {
  required: "Заполните поле.", too_long: "Значение слишком длинное.", invalid_format: "Проверьте формат значения.",
  not_allowed: "Это значение недоступно.", password_too_short: "Используйте пароль длиной от 15 символов.",
  password_too_long: "Используйте пароль длиной до 128 символов.", password_breached: "Этот пароль встречается в утечках. Выберите другой.",
  password_context: "Пароль не должен содержать email или название сервиса.", email_invalid: "Проверьте адрес электронной почты.",
  email_unsupported: "Адреса с не-ASCII символами до @ пока не поддерживаются.", name_forbidden_chars: "Уберите скрытые символы и ссылки из названия.",
  not_in_future: "Укажите дату в будущем.", timezone_unsupported: "Этот часовой пояс пока не поддерживается.",
};

/** A field code means something else on another field: the same `invalid_format` of a domain and of a funnel step. */
const PATH_FIELD_MESSAGES: readonly { readonly path: RegExp; readonly code: string; readonly text: string }[] = [
  { path: /^\/steps\/\d+\/source_class$/, code: "invalid_format", text: "Шаг воронки не может быть серверным событием." },
  { path: /^\/primary_goal_id$/, code: "no_visitor_identity", text: "Серверная цель не может быть основной: у неё нет посетителей для конверсии." },
  { path: /^\/primary_goal_id$/, code: "not_found", text: "Цель не найдена: возможно, её уже удалили. Обновите список целей." },
  { path: /^\/domains\/\d+$/, code: "invalid_format", text: "Проверьте домен: только имя сайта, например example.com, без схемы и пути." },
  { path: /^\/domains\/\d+$/, code: "domain_public_suffix", text: "Это публичный суффикс, а не домен сайта. Укажите домен целиком, например example.co.uk." },
  { path: /^\/domains\/\d+$/, code: "domain_single_label", text: "Укажите домен целиком, например example.com: одного слова недостаточно." },
  { path: /^\/expires_at$/, code: "too_far", text: "Срок действия — не больше 365 дней." },
  // createExport (create.rs): the period rules arrive as codes at `/from`, not as a generic format error.
  { path: /^\/from$/, code: "period_in_future", text: "Начало периода ещё не наступило. Выберите период, который уже начался." },
  { path: /^\/from$/, code: "from_after_to", text: "Начало периода не может быть позже конца." },
  { path: /^\/from$/, code: "invalid_format", text: "Укажите начало периода датой в формате ГГГГ-ММ-ДД." },
  { path: /^\/to$/, code: "invalid_format", text: "Укажите конец периода датой в формате ГГГГ-ММ-ДД." },
  { path: /^\/datasets$/, code: "invalid_format", text: "Проверьте выбор наборов данных: нужен хотя бы один, каждый не больше одного раза." },
  { path: /^\/filters$/, code: "too_long", text: "В экспорте не больше 10 фильтров. Уберите лишние." },
  { path: /^\/filters\/\d+$/, code: "filter_not_allowed", text: "Один из фильтров нельзя использовать в экспорте. Уберите его или заново откройте отчёт." },
  { path: /^\/filters\/\d+$/, code: "invalid_format", text: "Один из фильтров не удалось разобрать. Уберите его или заново откройте отчёт." },
];

function fieldText(path: string, code: string): string {
  return PATH_FIELD_MESSAGES.find((item) => item.code === code && item.path.test(path))?.text ?? FIELD_MESSAGES[code] ?? "Проверьте значение поля.";
}

/** The first field error at `name` or inside it (`steps/1` covers `/steps/1/source_class`). */
export function fieldError(error: unknown, name: string): string | undefined {
  if (!(error instanceof ApiError) || error.status !== 422) return undefined;
  const field = error.details?.fields?.find((field) => field.path === `/${name}` || field.path.startsWith(`/${name}/`));
  if (field === undefined) return undefined;
  return fieldText(field.path, error.code === "filter_not_allowed" ? error.code : field.code);
}

export function actionErrorText(error: unknown, operation?: ActionOperation): string {
  if (!(error instanceof ApiError)) return "Не удалось выполнить запрос. Проверьте соединение и повторите.";
  // The operation's own text first: a 503 `reports_restoring` of `updateProject` says why, not just «unavailable».
  const contextual = operation === undefined || error.code === "unknown" ? undefined : OPERATION_MESSAGES[operation]?.[error.code];
  if (contextual !== undefined) return contextual;
  if (error.status === 503) return "Сервис временно недоступен";
  if (error.status === 429) return `Слишком много запросов. Повторите через ${waitText(Math.ceil(error.retryAfterMs / 1_000))}.`;
  switch (error.code) {
    case "not_member": return "Нет доступа к этой организации.";
    case "insufficient_role": return "Недостаточно прав";
    case "invalid_credentials": return "Неверный email или пароль";
    case "token_invalid": return "Ссылка недействительна или срок её действия истёк. Запросите новое письмо.";
    case "already_exists": return "Этот адрес уже привязан к аккаунту. Войдите или восстановите пароль";
    case "invitation_email_mismatch": return "Войдите под адресом, на который отправлено приглашение.";
    case "sole_owner": return "Сначала передайте владение организациями, где вы единственный владелец.";
    case "last_owner": return "В организации должен остаться хотя бы один владелец.";
    case "reauth_required": return "Подтвердите действие паролем.";
    case "validation_failed": return "Проверьте отмеченные поля.";
    case "limit_exceeded": return "Достигнут допустимый предел. Измените запрос и повторите.";
    case "login_required": return "Для этого действия нужно войти.";
    case "deletion_not_cancellable": return "Удаление уже нельзя отменить.";
    case "invalid_state": case "version_conflict": return "Состояние изменилось. Обновите данные и повторите.";
    default: return "Не удалось выполнить действие. Повторите запрос.";
  }
}
