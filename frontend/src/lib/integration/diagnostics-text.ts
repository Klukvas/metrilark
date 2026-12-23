import type { Diagnostics } from "@/lib/reports/types";

/**
 * Words of the connection status (4-03 S5; stage-4-screens.md, «Диагностика»).
 * The status, its reason and next steps are closed lists of the contract
 * (`Diagnostics`), so every value has its sentence; a raw code is only ever a
 * second line for support (4-03 R12).
 */

export type DiagnosticStatus = Diagnostics["status"];
export type DiagnosticReason = NonNullable<Diagnostics["reason_code"]>;
export type NextStep = Diagnostics["next_steps"][number];

/** How the status looks: only `accepted` is a success; no traffic and no checks are neutral, not a failure. */
export type StatusTone = "positive" | "neutral" | "warning";

export const STATUS_TEXT: Readonly<Record<DiagnosticStatus, { readonly title: string; readonly description: string; readonly tone: StatusTone }>> = {
  not_checked: { title: "Проверок ещё не было", description: "Установите трекер и запустите проверку: выдайте токен и откройте сайт или отправьте событие с сервера.", tone: "neutral" },
  not_detected: { title: "События проверки не обнаружены", description: "Токен проверки истёк, а событий с ним не пришло.", tone: "warning" },
  accepted: { title: "События принимаются", description: "Приём работает. События проверки не входят в отчёты.", tone: "positive" },
  processing_delayed: { title: "Обработка задержана", description: "Принятые события сохранены и появятся в отчётах после обработки.", tone: "warning" },
  rejected: { title: "События отклонены", description: "Приём отказал последним событиям этой среды.", tone: "warning" },
  no_traffic: { title: "Нет событий за 24 часа", description: "Раньше события поступали. Отсутствие трафика само по себе не означает поломку.", tone: "neutral" },
  check_unavailable: { title: "Проверка сейчас недоступна", description: "Состояние сбора пока неизвестно. Мы продолжаем проверять автоматически.", tone: "neutral" },
};

export const REASON_TEXT: Readonly<Record<DiagnosticReason, string>> = {
  diagnostic_token_expired: "Срок токена проверки истёк.",
  diagnostic_token_exhausted: "Токен проверки уже принял 10 событий.",
  diagnostic_token_replaced: "Выдан новый токен, прежний погашен.",
  diagnostic_token_mismatch: "Токен выдан для другой среды.",
  invalid_payload: "События не прошли проверку формата.",
  payload_too_large: "Запрос с событиями слишком большой.",
  invalid_occurred_at: "У событий неверное время.",
  event_too_old: "События слишком старые для приёма.",
  hostname_not_allowed: "Сайт не входит в домены проекта.",
  event_name_blocked: "Имя события заблокировано в настройках проекта.",
  quota_exceeded: "Превышена квота событий организации.",
  rate_limited: "Слишком много событий: сработало ограничение частоты.",
  temporarily_unavailable: "Приём событий был временно недоступен.",
};

/** `counters.rejected_by_code` is the closed list of ingest outcomes: the reason's sentence, or one for the token that was never issued. */
export function rejectionText(code: string): string | undefined {
  if (code === "diagnostic_token_invalid") return "Токен проверки не опознан.";
  return Object.hasOwn(REASON_TEXT, code) ? REASON_TEXT[code as DiagnosticReason] : undefined;
}

/** `counters.privacy_redactions` keys are rule ids or property names; only the rule ids the contract fixes have a sentence. */
const REDACTION_TEXT: Readonly<Record<string, string>> = {
  email_in_url: "Адрес почты в ссылке страницы заменён на метку.",
};
export const redactionText = (key: string): string | undefined => (Object.hasOwn(REDACTION_TEXT, key) ? REDACTION_TEXT[key] : undefined);

export const NEXT_STEP_TEXT: Readonly<Record<NextStep, string>> = {
  check_domain: "Проверьте домены проекта: сайт должен быть среди них.",
  check_environment: "Проверьте, что публичный идентификатор или ключ взят из выбранной среды.",
  check_csp: "Проверьте, разрешает ли политика CSP сайта загрузку скрипта и отправку событий.",
  check_adblock: "Проверьте, не блокирует ли расширение браузера отправку событий.",
  check_spa_mode: "Проверьте отслеживание переходов внутри приложения.",
  check_backend_key: "Проверьте серверный ключ и его среду. Не вставляйте ключ в браузер.",
  retry_check: "Повторите проверку после настройки.",
  wait_processing: "Подождите завершения обработки. Принятые события уже сохранены.",
};
