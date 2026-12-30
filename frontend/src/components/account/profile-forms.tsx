"use client";

import { useId, useState, type FormEvent } from "react";

import { AuthFeedback, AuthField, PASSWORD_HINT, valueOf } from "@/components/auth/ui";
import { useAction } from "@/lib/actions/use-action";
import { unwrap } from "@/lib/api/client";
import type { components } from "@/lib/api/schema.gen";
import { GMAIL_RELINK_TEXT } from "@/lib/auth/google-texts";
import type { SignInMethods } from "@/lib/auth/sign-in-methods";
import { EMAIL_INPUT_PROPS } from "@/lib/security/email-input";
import { useServices } from "@/lib/services";
import { accountPanelClass, linkButtonClass, primaryButtonClass, secondaryButtonClass } from "@/components/controls";

type User = components["schemas"]["CurrentUser"];

export function ProfileForm({ user, onChanged }: { readonly user: User; readonly onChanged: () => Promise<void> }) {
  const { api } = useServices();
  const action = useAction();
  const [saved, setSaved] = useState(false);
  const submit = (event: FormEvent<HTMLFormElement>) => {
    event.preventDefault();
    const form = new FormData(event.currentTarget);
    setSaved(false);
    void action.run(async () => {
      unwrap(await api.PATCH("/me", { body: { name: valueOf(form, "name") || null } }));
      setSaved(true);
      await onChanged();
    });
  };
  return <form onSubmit={submit} className={accountPanelClass}>
    <h2 className="text-lg font-semibold">Профиль</h2>
    <p className="break-words text-sm text-text-secondary">Email: {user.email}</p>
    <AuthField label="Имя" name="name" autoComplete="name" defaultValue={user.name ?? ""} maxLength={100} error={action.fieldError("name")} />
    {saved && <p role="status" className="text-sm">Имя сохранено</p>}
    <AuthFeedback action={action} />
    <button className={`${primaryButtonClass} self-start`} disabled={action.pending || action.remaining > 0}>Сохранить имя</button>
  </form>;
}

/**
 * A change of password drops Google unless asked to keep it; only a password
 * never set keeps it anyway (ADR-0014 п. 9). The API says «never set» only as
 * `step_up: "google"`: otherwise `password: false` may also be a locked
 * password, whose change drops the link, so nothing is promised then.
 */
function GoogleOnPasswordChange({ methods }: { readonly methods: SignInMethods | undefined }) {
  if (methods === undefined) return <p className="text-sm text-text-secondary">Если к аккаунту подключён Google, смена пароля может отключить его. {GMAIL_RELINK_TEXT}</p>;
  if (methods.google === null) return null;
  if (methods.step_up === "google") return <p className="text-sm text-text-secondary">Вход через Google останется подключённым.</p>;
  return <div className="flex flex-col gap-2 text-sm">
    <label className="flex min-h-11 items-center gap-3"><input type="checkbox" name="keep_google" className="size-5 shrink-0" />Оставить вход через Google</label>
    <p className="text-text-secondary">Без этой отметки Google {methods.password ? "будет отключён" : "может быть отключён"}. {GMAIL_RELINK_TEXT}</p>
  </div>;
}

export function PasswordForm({ methods, onChanged }: { readonly methods?: SignInMethods | undefined; readonly onChanged: () => Promise<void> }) {
  const { api, csrfTokenRef } = useServices();
  const action = useAction();
  const [saved, setSaved] = useState(false);
  const [mismatch, setMismatch] = useState(false);
  const submit = (event: FormEvent<HTMLFormElement>) => {
    event.preventDefault();
    const element = event.currentTarget;
    const form = new FormData(element);
    const password = valueOf(form, "new_password");
    if (password !== valueOf(form, "confirm_password")) { setMismatch(true); return; }
    setMismatch(false);
    setSaved(false);
    const keepGoogle = form.has("keep_google");
    void action.run(async () => {
      unwrap(await api.POST("/me/password", { body: { new_password: password, ...(keepGoogle ? { keep_google: true } : {}) } }));
      // The current cookie rotated; let the existing CSRF refresh obtain
      // the new token before the next authenticated write.
      csrfTokenRef.current = null;
      element.reset();
      setSaved(true);
      await onChanged();
    });
  };
  return <form onSubmit={submit} className={accountPanelClass}>
    <h2 className="text-lg font-semibold">Сменить пароль</h2>
    <AuthField label="Новый пароль" name="new_password" type="password" autoComplete="new-password" required hint={PASSWORD_HINT} error={action.fieldError("new_password")} />
    <AuthField label="Повторите пароль" name="confirm_password" type="password" autoComplete="new-password" required error={mismatch ? "Пароли не совпадают" : undefined} />
    <p className="text-sm text-text-secondary">После смены пароля остальные сессии будут завершены.</p>
    <GoogleOnPasswordChange methods={methods} />
    {saved && <p role="status" className="text-sm">Пароль изменён</p>}
    <AuthFeedback action={action} />
    <button className={`${primaryButtonClass} self-start`} disabled={action.pending || action.remaining > 0}>Сменить пароль</button>
  </form>;
}

export function EmailChangeForm({ methods, user, onChanged }: { readonly methods?: SignInMethods | undefined; readonly user: User; readonly onChanged: () => Promise<void> }) {
  const { api } = useServices();
  const action = useAction();
  const cancel = useAction();
  const [sentTo, setSentTo] = useState<string | null>(null);
  const [cancelled, setCancelled] = useState(false);
  const cancelHintId = useId();
  const request = (email: string) => void action.run(async () => {
    unwrap(await api.POST("/me/email", { body: { email } }));
    setSentTo(email);
    setCancelled(false);
    await onChanged();
  });
  const submit = (event: FormEvent<HTMLFormElement>) => {
    event.preventDefault();
    request(valueOf(new FormData(event.currentTarget), "email"));
  };
  const cancelChange = () => void cancel.run(async () => {
    unwrap(await api.DELETE("/me/email"));
    setSentTo(null);
    setCancelled(true);
    await onChanged();
  });
  const pending = action.pending || cancel.pending;
  return <section className={accountPanelClass}>
    <h2 className="text-lg font-semibold">Сменить email</h2>
    <form onSubmit={submit} className="flex flex-col gap-4">
      <AuthField {...EMAIL_INPUT_PROPS} label="Новый email" name="email" autoComplete="email" error={action.fieldError("email")} />
      <p className="text-sm text-text-secondary">Новый адрес начнёт действовать после подтверждения по ссылке из письма. Остальные сессии будут завершены.</p>
      {methods?.google ? <p className="text-sm text-text-secondary">Вход через Google сохранится и после смены адреса. Отключить его можно в разделе «Способы входа».</p> : null}
      <button className={`${primaryButtonClass} self-start`} disabled={pending || action.remaining > 0}>Отправить письмо подтверждения</button>
    </form>
    {sentTo !== null && <div className="flex flex-col gap-3">
      <p role="status" className="break-words text-sm">Письмо отправлено на {sentTo}</p>
      <button type="button" className={`${secondaryButtonClass} self-start`} onClick={() => request(sentTo)} disabled={pending || action.remaining > 0}>Отправить заново</button>
    </div>}
    {user.email_change_pending && <div className="flex flex-col gap-1"><p id={cancelHintId} className="text-sm text-text-secondary">Если вы запросили смену по ошибке, отмените её — ссылка из письма перестанет работать</p>
      <button type="button" className={linkButtonClass} aria-describedby={cancelHintId} onClick={cancelChange} disabled={pending || cancel.remaining > 0}>Отменить смену email</button>
    </div>}
    {cancelled && <p role="status" className="text-sm">Смена email отменена. Прежние ссылки больше не действуют.</p>}
    <AuthFeedback action={action} />
    <AuthFeedback action={cancel} />
  </section>;
}
