"use client";

import { useState, type FormEvent } from "react";

import { AuthFeedback, AuthField, authButton, authPanel, valueOf } from "@/components/auth/ui";
import { useAction } from "@/lib/actions/use-action";
import { unwrap } from "@/lib/api/client";
import { EMAIL_INPUT_PROPS } from "@/lib/security/email-input";
import { useServices } from "@/lib/services";
import { announce } from "@/lib/session/broadcast";
import { returnPathFromSearch, returnUrlWithin } from "@/lib/session/return-address";

export function LoginForm() {
  const { api, csrfTokenRef } = useServices();
  const action = useAction();
  const submit = (event: FormEvent<HTMLFormElement>) => {
    event.preventDefault();
    const form = new FormData(event.currentTarget);
    void action.run(async () => {
      const session = unwrap(await api.POST("/auth/login", { body: { email: valueOf(form, "email"), password: valueOf(form, "password") } }));
      csrfTokenRef.current = session.csrf_token;
      announce({ type: "access_changed" });
      window.location.assign(returnUrlWithin(returnPathFromSearch(window.location.search), window.location.origin));
    });
  };
  return <form onSubmit={submit} className={authPanel}>
    <AuthField {...EMAIL_INPUT_PROPS} label="Email" name="email" autoComplete="username" error={action.fieldError("email")} />
    <AuthField label="Пароль" name="password" type="password" autoComplete="current-password" required error={action.fieldError("password")} />
    <AuthFeedback action={action} />
    <button className={authButton} disabled={action.pending || action.remaining > 0}>Войти</button>
  </form>;
}

export function EmailRequestForm({ kind }: { readonly kind: "register" | "recovery" }) {
  const { api } = useServices();
  const action = useAction();
  const [sent, setSent] = useState(false);
  const submit = (event: FormEvent<HTMLFormElement>) => {
    event.preventDefault();
    const form = new FormData(event.currentTarget);
    void action.run(async () => {
      const body = { email: valueOf(form, "email") };
      if (kind === "register") unwrap(await api.POST("/auth/register", { body }));
      else unwrap(await api.POST("/auth/recovery", { body }));
      setSent(true);
    });
  };
  return <form onSubmit={submit} className={authPanel}>
    <p className="text-sm text-text-secondary">{kind === "register" ? "Укажите email. Пароль вы зададите после подтверждения адреса." : "Укажите email аккаунта. Мы отправим ссылку для восстановления доступа."}</p>
    <AuthField {...EMAIL_INPUT_PROPS} label="Email" name="email" autoComplete="email" error={action.fieldError("email")} />
    {sent && <p role="status" className="text-sm">Проверьте почту</p>}
    <AuthFeedback action={action} />
    <button className={authButton} disabled={action.pending || action.remaining > 0}>{sent ? "Отправить заново" : kind === "register" ? "Зарегистрироваться" : "Восстановить доступ"}</button>
  </form>;
}
