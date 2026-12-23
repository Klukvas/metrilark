"use client";

import Link from "next/link";

import { useState, type FormEvent } from "react";

import { useTokenAction, useTokenGeneration, type TokenGeneration } from "@/components/auth/token-action";
import { AuthFeedback, AuthField, PASSWORD_HINT, authButton, authPanel, valueOf } from "@/components/auth/ui";
import { unwrap } from "@/lib/api/client";
import { ApiError } from "@/lib/api/errors";
import { useServices } from "@/lib/services";
import { announce } from "@/lib/session/broadcast";

export function MissingToken({ ready }: { readonly ready: boolean }) {
  return <p role={ready ? "alert" : "status"} className="text-sm text-text-secondary">{ready ? "В ссылке нет действительного токена. Откройте ссылку из письма или запросите новое." : "Подготавливаем ссылку…"}</p>;
}

export function TokenPasswordForm({ kind }: { readonly kind: "verify" | "recover" }) {
  const source = useTokenGeneration();
  return source.ready ? <TokenPasswordScenario key={`${kind}:${source.generation}`} kind={kind} source={source} /> : <MissingToken ready={false} />;
}

function TokenPasswordScenario({ kind, source }: { readonly kind: "verify" | "recover"; readonly source: TokenGeneration }) {
  const { api, csrfTokenRef } = useServices();
  const tokenAction = useTokenAction(source);
  const { action } = tokenAction;
  const [mismatch, setMismatch] = useState(false);
  const submit = (event: FormEvent<HTMLFormElement>) => {
    event.preventDefault();
    const form = new FormData(event.currentTarget);
    const password = valueOf(form, "password");
    if (password !== valueOf(form, "confirm_password")) { setMismatch(true); return; }
    setMismatch(false);
    void tokenAction.run(async (token, isCurrent) => {
      const body = { token, password };
      const session = kind === "verify"
        ? unwrap(await api.POST("/auth/register/confirm", { body, signal: source.signal }))
        : unwrap(await api.POST("/auth/recovery/confirm", { body, signal: source.signal }));
      if (!isCurrent()) return;
      csrfTokenRef.current = session.csrf_token;
      tokenAction.forget();
      announce({ type: "access_changed" });
      window.location.assign(new URL("/", window.location.origin).href);
    });
  };
  const alreadyExists = kind === "verify" && action.error instanceof ApiError && action.error.code === "already_exists";
  if (tokenAction.token === null) return <MissingToken ready={tokenAction.ready} />;
  return <form onSubmit={submit} className={authPanel}>
    <AuthField label="Новый пароль" name="password" type="password" autoComplete="new-password" required hint={PASSWORD_HINT} error={action.fieldError("password")} />
    <AuthField label="Повторите пароль" name="confirm_password" type="password" autoComplete="new-password" required error={mismatch ? "Пароли не совпадают" : undefined} />
    <AuthFeedback action={action} message={alreadyExists ? "Этот адрес уже привязан к аккаунту. Войдите или восстановите пароль" : tokenAction.message} />
    <button className={authButton} disabled={action.pending || action.remaining > 0 || alreadyExists}>{kind === "verify" ? "Подтвердить email и создать аккаунт" : "Сохранить новый пароль"}</button>
  </form>;
}

export function ConfirmEmailForm() {
  const source = useTokenGeneration();
  return source.ready ? <ConfirmEmailScenario key={source.generation} source={source} /> : <MissingToken ready={false} />;
}

function ConfirmEmailScenario({ source }: { readonly source: TokenGeneration }) {
  const { api } = useServices();
  const tokenAction = useTokenAction(source);
  const { action } = tokenAction;
  const [done, setDone] = useState(false);
  const confirm = () => void tokenAction.run(async (token, isCurrent) => {
    unwrap(await api.POST("/auth/email/confirm", { body: { token }, signal: source.signal }));
    if (!isCurrent()) return;
    tokenAction.forget();
    announce({ type: "access_changed" });
    setDone(true);
  });
  if (done) return <p role="status">Email изменён. <Link prefetch={false} href="/login" className="underline">Войти в аккаунт</Link></p>;
  if (tokenAction.token === null) return <MissingToken ready={tokenAction.ready} />;
  const alreadyExists = action.error instanceof ApiError && action.error.code === "already_exists";
  return <section className={authPanel}>
    <p className="text-sm text-text-secondary">Нажмите кнопку, чтобы подтвердить новый адрес. Остальные сессии аккаунта будут завершены.</p>
    <AuthFeedback action={action} message={alreadyExists ? "Адрес уже привязан к другому аккаунту, ваш адрес не изменён" : tokenAction.message} />
    <button type="button" className={authButton} onClick={confirm} disabled={action.pending || action.remaining > 0 || alreadyExists}>Подтвердить новый email</button>
  </section>;
}
