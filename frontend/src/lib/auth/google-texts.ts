import { ApiError, type ErrorCode } from "@/lib/api/errors";

/** A gmail.com mailbox is vouched for by Google itself (ADR-0014 п. 9), so disconnecting is not a lock. */
export const GMAIL_RELINK_TEXT = "Адрес @gmail.com подключится снова автоматически при следующем входе через этот аккаунт Google.";

export const NEEDS_PASSWORD_TEXT = "Чтобы отключить Google, сначала задайте пароль: без него войти в аккаунт будет нечем.";

/**
 * The same code means different things to different operations: who is signed
 * in, and whether the account has a password, depends on where it came from.
 * `complete` serves all three flows and cannot tell them apart.
 */
export type GoogleOperation = "sign_in" | "complete" | "link" | "disconnect" | "step_up";

type Texts = Partial<Record<ErrorCode, string>>;

const CONFLICT = "Этот аккаунт Google нельзя использовать: уже есть другая привязка. Войдите с паролем или восстановите доступ.";
const SWITCHED_OFF = "Вход через Google сейчас выключен.";
const UNAVAILABLE = "Google сейчас недоступен. Повторите позже.";

const GOOGLE_ERROR_TEXTS: Readonly<Record<GoogleOperation, Texts>> = {
  sign_in: { not_found: SWITCHED_OFF, temporarily_unavailable: "Вход через Google сейчас недоступен. Войдите с паролем или повторите позже." },
  complete: {
    google_sign_in_failed: "Не получилось подтвердить вход через Google. Начните заново.",
    google_account_conflict: CONFLICT,
    password_required: "У аккаунта есть пароль: подтвердите действие паролем.",
    not_found: SWITCHED_OFF,
    temporarily_unavailable: UNAVAILABLE,
  },
  link: { google_account_conflict: CONFLICT, not_found: "Подключение Google сейчас выключено.", temporarily_unavailable: "Google сейчас недоступен. Подключите его позже." },
  // A missing link is not a refusal to show: the section reads the methods again.
  disconnect: {
    password_required: NEEDS_PASSWORD_TEXT,
    temporarily_unavailable: "Не удалось отключить Google: сервис временно недоступен. Повторите позже.",
  },
  step_up: {
    password_required: "У аккаунта есть пароль: обновите страницу и подтвердите действие паролем.",
    not_found: "Подтверждение через Google сейчас выключено. Восстановите доступ по email и задайте пароль.",
    temporarily_unavailable: UNAVAILABLE,
  },
};

/** The text of a refusal by a Google operation; `undefined` leaves it to the shared texts. */
export function googleErrorText(error: unknown, operation: GoogleOperation): string | undefined {
  return error instanceof ApiError && error.code !== "unknown" ? GOOGLE_ERROR_TEXTS[operation][error.code] : undefined;
}
