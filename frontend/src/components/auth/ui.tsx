"use client";

import Link from "next/link";
import { usePathname } from "next/navigation";

import { useId, useState, type InputHTMLAttributes, type ReactNode } from "react";

import type { useAction } from "@/lib/actions/use-action";
import { waitText } from "@/lib/actions/wait-text";
import { ApiError } from "@/lib/api/errors";
import { primaryButtonClass } from "@/components/controls";

export const authButton = primaryButtonClass;
export const authPanel = "flex flex-col gap-4 rounded-card border border-border bg-surface p-5";

export function AuthFrame({ title, children }: { readonly title: string; readonly children: ReactNode }) {
  const pathname = usePathname();
  return <main id="content" className="mx-auto flex min-h-dvh w-full max-w-lg flex-col gap-6 pb-[max(2.5rem,env(safe-area-inset-bottom))] pl-[max(1rem,env(safe-area-inset-left))] pr-[max(1rem,env(safe-area-inset-right))] pt-[max(2.5rem,env(safe-area-inset-top))] md:py-16">
    <Link prefetch={false} href="/" className="text-sm font-semibold text-text-secondary">Metrilark</Link>
    <h1 className="text-2xl font-semibold">{title}</h1>
    {children}
    <nav aria-label="Доступ к аккаунту" className="flex flex-wrap gap-4 text-sm text-text-secondary">
      {pathname !== "/login" && <Link prefetch={false} href="/login" className="underline underline-offset-4">Вход</Link>}
      {pathname !== "/register" && <Link prefetch={false} href="/register" className="underline underline-offset-4">Регистрация</Link>}
      {pathname !== "/recovery" && <Link prefetch={false} href="/recovery" className="underline underline-offset-4">Восстановить пароль</Link>}
    </nav>
  </main>;
}

/** `hint` sits under the field and is read with it (`aria-describedby`), so it is heard where the user types, not before the form. */
const authInputClass = "min-h-11 w-full min-w-0 rounded-control border border-control-border bg-surface px-3 py-2 text-sm disabled:opacity-50";

/** The eye of a password field: a button in the field's own box, never a submit; its state is `aria-pressed`. */
/** The name stays «Показать пароль: <поле>» and only `aria-pressed` changes, so a reader never hears a name and a state that disagree. */
function ShowPasswordToggle({ label, isShown, onToggle }: { readonly label: string; readonly isShown: boolean; readonly onToggle: () => void }) {
  return <button type="button" aria-label={`Показать пароль: ${label}`} aria-pressed={isShown} onClick={onToggle}
    className={`absolute inset-y-0 right-0 min-w-11 rounded-r-control border-l px-3 text-sm ${isShown ? "border-selected-indicator bg-selected font-semibold text-on-selected" : "border-control-border text-text-secondary hover:bg-surface-raised"}`}>
    {isShown ? "Скрыть" : "Показать"}
  </button>;
}

export function AuthField({ label, error, hint, type, ...props }: InputHTMLAttributes<HTMLInputElement> & { readonly label: string; readonly error?: string | undefined; readonly hint?: string | undefined }) {
  const id = useId();
  const [isPasswordShown, setPasswordShown] = useState(false);
  const isPassword = type === "password";
  const describedBy = [hint ? `${id}-hint` : null, error ? `${id}-error` : null].filter((part) => part !== null).join(" ");
  const input = <input {...props} type={isPassword && isPasswordShown ? "text" : type} id={id} aria-invalid={error ? true : undefined} aria-describedby={describedBy === "" ? undefined : describedBy}
    className={isPassword ? `${authInputClass} pr-28` : authInputClass} />;
  return <div className="flex flex-col gap-2">
    <label htmlFor={id} className="text-sm font-medium">{label}</label>
    {isPassword ? <div className="relative">{input}<ShowPasswordToggle label={label} isShown={isPasswordShown} onToggle={() => setPasswordShown((current) => !current)} /></div> : input}
    {hint && <p id={`${id}-hint`} className="text-sm text-text-secondary">{hint}</p>}
    {error && <p id={`${id}-error`} className="text-sm text-danger">{error}</p>}
  </div>;
}

function authErrorText(error: unknown): string {
  if (!(error instanceof ApiError)) return "Нет связи с сервером. Проверьте подключение и повторите действие.";
  switch (error.code) {
    case "invalid_credentials": return "Неверный email или пароль";
    case "validation_failed": return "Проверьте отмеченные поля.";
    case "rate_limited": return "Слишком много запросов. Дождитесь окончания таймера и повторите действие.";
    case "temporarily_unavailable": return "Сервис временно недоступен. Повторите действие после окончания таймера.";
    case "invitation_email_mismatch": return "Приглашение отправлено на другой адрес. Войдите под адресом получателя.";
    case "login_required": return "Для этого адреса уже есть аккаунт. Войдите, чтобы принять приглашение.";
    case "already_exists": return "Вы уже участвуете в этой организации. Перейдите в кабинет.";
    case "limit_exceeded": return "Достигнут лимит участников или организаций. Обратитесь к владельцу организации.";
    case "organization_deleting": return "Организация удаляется. Приглашение принять нельзя.";
    case "reauth_required": return "Подтвердите пароль, затем повторите действие.";
    case "sole_owner": return "Сначала передайте роль владельца в перечисленных организациях другому участнику.";
    case "insufficient_role": return "У вашей роли нет доступа к этому действию.";
    default: return "Не удалось выполнить действие. Повторите попытку.";
  }
}

export function AuthFeedback({ action, message }: { readonly action: ReturnType<typeof useAction>; readonly message?: string | undefined }) {
  return <>
    {action.pending && <p role="status" className="text-sm text-text-secondary">Выполняется…</p>}
    {action.error != null && <p role="alert" className="rounded-control border border-danger bg-danger-subtle p-3 text-sm">{message ?? authErrorText(action.error)}</p>}
    {action.remaining > 0 && <div className="text-sm text-text-secondary"><p role="status">Дождитесь окончания таймера перед повтором.</p><p aria-live="off" className="tabular-nums">Повторить можно через {waitText(action.remaining)}</p></div>}
  </>;
}

export function valueOf(form: FormData, name: string): string {
  const value = form.get(name);
  return typeof value === "string" ? value : "";
}

export const PASSWORD_HINT = "От 15 до 128 символов. Можно использовать фразу, любые символы и вставку из менеджера паролей.";
