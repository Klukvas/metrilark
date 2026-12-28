"use client";

import Link from "next/link";
import { useEffect, useRef, useState, type FormEvent } from "react";

import { AuthFeedback, AuthField, authButton, authLink, authPanel, valueOf } from "@/components/auth/ui";
import { useAction } from "@/lib/actions/use-action";
import { unwrap } from "@/lib/api/client";
import { EMAIL_INPUT_PROPS } from "@/lib/security/email-input";
import { useServices } from "@/lib/services";
import { announce } from "@/lib/session/broadcast";
import { returnPathFromSearch, returnUrlWithin } from "@/lib/session/return-address";

/** A rejected field takes the focus: the submit button lost it while the request was running. */
function useRejectedFieldFocus(error: unknown) {
  const formRef = useRef<HTMLFormElement>(null);
  useEffect(() => {
    if (error !== null) formRef.current?.querySelector<HTMLElement>("[aria-invalid='true']")?.focus();
  }, [error]);
  return formRef;
}

/** The address typed so far, kept outside the form: the dialog's tabs share it. */
interface TypedEmail {
  readonly email: string;
  readonly setEmail: (email: string) => void;
}

export function LoginForm({ typedEmail }: { readonly typedEmail?: TypedEmail }) {
  const { api, csrfTokenRef } = useServices();
  const action = useAction();
  const formRef = useRejectedFieldFocus(action.error);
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
  return <form ref={formRef} onSubmit={submit} className={authPanel}>
    <AuthField {...EMAIL_INPUT_PROPS} data-autofocus label="Email" name="email" autoComplete="username" defaultValue={typedEmail?.email} onChange={(event) => typedEmail?.setEmail(event.currentTarget.value)} error={action.fieldError("email")} />
    <AuthField label="Пароль" name="password" type="password" autoComplete="current-password" required error={action.fieldError("password")} />
    <AuthFeedback action={action} />
    <button className={authButton} disabled={action.pending || action.remaining > 0}>Войти</button>
    <Link prefetch={false} href="/recovery" className={authLink}>Восстановить пароль</Link>
  </form>;
}

/** The request behind registration and recovery: an email goes out, a letter comes back. */
export function useEmailRequest(kind: "register" | "recovery") {
  const { api } = useServices();
  const action = useAction();
  const [email, setEmail] = useState("");
  const [sentTo, setSentTo] = useState<string | null>(null);
  const submit = (event: FormEvent<HTMLFormElement>) => {
    event.preventDefault();
    const form = new FormData(event.currentTarget);
    // The «letter sent» state has no field: a repeat goes to the same address.
    const address = form.has("email") ? valueOf(form, "email") : email;
    void action.run(async () => {
      const body = { email: address };
      if (kind === "register") unwrap(await api.POST("/auth/register", { body }));
      else unwrap(await api.POST("/auth/recovery", { body }));
      setEmail(address);
      setSentTo(address);
    });
  };
  return { action, email, setEmail, sentTo, submit, changeAddress: () => setSentTo(null) };
}

type EmailRequest = ReturnType<typeof useEmailRequest>;

/** The dialog owns the request: once the letter is sent, its tabs give way to the answer. */
export function RegisterForm({ request, sentTitleId }: { readonly request: EmailRequest; readonly sentTitleId: string }) {
  const { action, email, setEmail, sentTo, submit, changeAddress } = request;
  const formRef = useRejectedFieldFocus(action.error);
  const titleRef = useRef<HTMLHeadingElement>(null);
  const wasSent = useRef(false);
  // The control that had the focus is replaced in both directions: the focus follows, instead of dropping to the page.
  useEffect(() => {
    if (sentTo !== null) titleRef.current?.focus();
    else if (wasSent.current) formRef.current?.querySelector<HTMLElement>("[data-autofocus]")?.focus();
    wasSent.current = sentTo !== null;
  }, [sentTo, formRef]);
  return <form ref={formRef} onSubmit={submit} className={authPanel}>
    {sentTo === null ? <>
      <p className="text-sm text-text-secondary">Мы отправим письмо со ссылкой. Пароль вы зададите после подтверждения адреса.</p>
      <AuthField {...EMAIL_INPUT_PROPS} data-autofocus label="Email" name="email" autoComplete="email" defaultValue={email} onChange={(event) => setEmail(event.currentTarget.value)} error={action.fieldError("email")} />
    </> : <div role="status" className="flex flex-col gap-3 pt-2">
      <h2 ref={titleRef} id={sentTitleId} tabIndex={-1} className="mb-2 text-2xl font-bold outline-hidden">Проверьте почту</h2>
      <p className="text-base">Если адрес указан верно, на <strong className="break-words">{sentTo}</strong> придёт письмо со ссылкой.</p>
      <p className="text-sm text-text-secondary">Откройте ссылку, чтобы подтвердить адрес и задать пароль.</p>
    </div>}
    <AuthFeedback action={action} />
    <button className={authButton} disabled={action.pending || action.remaining > 0}>{sentTo === null ? "Зарегистрироваться" : "Отправить заново"}</button>
    {sentTo === null ? null : <button type="button" onClick={changeAddress} disabled={action.pending} className={authLink}>Изменить адрес</button>}
  </form>;
}

export function RecoveryForm() {
  const { action, sentTo, submit } = useEmailRequest("recovery");
  return <form onSubmit={submit} className={authPanel}>
    <p className="text-sm text-text-secondary">Укажите email аккаунта. Мы отправим ссылку для восстановления доступа.</p>
    <AuthField {...EMAIL_INPUT_PROPS} label="Email" name="email" autoComplete="email" error={action.fieldError("email")} />
    {sentTo !== null && <p role="status" className="text-sm">Проверьте почту</p>}
    <AuthFeedback action={action} />
    <button className={authButton} disabled={action.pending || action.remaining > 0}>{sentTo === null ? "Восстановить доступ" : "Отправить заново"}</button>
  </form>;
}
