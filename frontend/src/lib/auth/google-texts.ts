import { ApiError, type ErrorCode } from "@/lib/api/errors";

/** A gmail.com mailbox is vouched for by Google itself (ADR-0014 п. 9), so disconnecting is not a lock. */
export const GMAIL_RELINK_TEXT = "Адрес @gmail.com подключится снова автоматически при следующем входе через этот аккаунт Google.";

const GOOGLE_ERROR_TEXTS: Partial<Record<ErrorCode, string>> = {
  google_sign_in_failed: "Не получилось войти через Google. Начните вход заново.",
  google_account_conflict: "Этот аккаунт Google нельзя использовать: уже есть другая привязка. Войдите с паролем или восстановите доступ.",
  password_required: "У аккаунта есть пароль: подтвердите действие паролем.",
  not_found: "Вход через Google сейчас выключен.",
  temporarily_unavailable: "Вход через Google сейчас недоступен. Войдите с паролем или повторите позже.",
};

/** The text of a refusal by a Google operation; `undefined` leaves it to the shared texts. */
export function googleErrorText(error: unknown): string | undefined {
  return error instanceof ApiError && error.code !== "unknown" ? GOOGLE_ERROR_TEXTS[error.code] : undefined;
}
