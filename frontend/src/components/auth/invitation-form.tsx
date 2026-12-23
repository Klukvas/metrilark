"use client";

import Link from "next/link";

import { useState, type FormEvent } from "react";

import { MissingToken } from "@/components/auth/token-forms";
import { useTokenAction, useTokenGeneration, type TokenGeneration } from "@/components/auth/token-action";
import { AuthFeedback, AuthField, PASSWORD_HINT, authButton, authPanel, valueOf } from "@/components/auth/ui";
import { secondaryButtonClass } from "@/components/controls";
import { useAction } from "@/lib/actions/use-action";
import { unwrap } from "@/lib/api/client";
import { formatDateTime } from "@/lib/time/format";
import { ApiError } from "@/lib/api/errors";
import type { components } from "@/lib/api/schema.gen";
import { EMAIL_INPUT_PROPS } from "@/lib/security/email-input";
import { useServices } from "@/lib/services";
import { announce } from "@/lib/session/broadcast";

const roles = { owner: "владелец", admin: "администратор", viewer: "наблюдатель" };
type Invitation = components["schemas"]["InvitationLookup"];
type User = components["schemas"]["CurrentUser"];

export function InvitationForm() {
  const source = useTokenGeneration();
  return source.ready ? <InvitationScenario key={source.generation} source={source} /> : <MissingToken ready={false} />;
}

function InvitationScenario({ source }: { readonly source: TokenGeneration }) {
  const { api, csrfTokenRef } = useServices();
  const tokenAction = useTokenAction(source);
  const { action } = tokenAction;
  const login = useAction();
  const logout = useAction();
  const [invitation, setInvitation] = useState<Invitation | null>(null);
  const [user, setUser] = useState<User | null>(null);
  const [needsLogin, setNeedsLogin] = useState(false);
  const [mismatch, setMismatch] = useState(false);
  const [sessionExpired, setSessionExpired] = useState(false);

  const lookup = () => void tokenAction.run(async (token, isCurrent) => {
    const found = unwrap(await api.POST("/auth/invitations/lookup", { body: { token }, signal: source.signal }));
    if (!isCurrent()) return;
    // A one-shot read after the user's click, never a polling session query.
    const sessionResult = await api.GET("/session", { signal: source.signal });
    if (sessionResult.response.status !== 401) {
      const session = unwrap(sessionResult);
      if (!isCurrent()) return;
      csrfTokenRef.current = session.csrf_token;
      setUser(session.user);
    }
    if (!isCurrent()) return;
    setInvitation(found);
    setNeedsLogin(found.account_exists);
  });

  const signIn = (event: FormEvent<HTMLFormElement>) => {
    event.preventDefault();
    const form = new FormData(event.currentTarget);
    if (invitation === null) return;
    void login.run(async () => {
      if (!source.isCurrent()) return;
      const session = unwrap(await api.POST("/auth/login", { body: { email: invitation.email, password: valueOf(form, "password") }, signal: source.signal }));
      if (!source.isCurrent()) return;
      csrfTokenRef.current = session.csrf_token;
      setUser(session.user);
      setSessionExpired(false);
      announce({ type: "access_changed" });
    });
  };

  const accept = (event: FormEvent<HTMLFormElement>) => {
    event.preventDefault();
    const form = new FormData(event.currentTarget);
    const password = valueOf(form, "password");
    if (user === null && password !== valueOf(form, "confirm_password")) { setMismatch(true); return; }
    setMismatch(false);
    void tokenAction.run(async (token, isCurrent) => {
      try {
        // The cookie can expire or change while this page remains open. Read
        // it again on the explicit accept action before choosing its payload.
        const current = await api.GET("/session", { signal: source.signal });
        const currentSession = current.response.status === 401 ? null : unwrap(current);
        if (!isCurrent()) return;
        let currentUser: User | null = null;
        if (currentSession === null) {
          csrfTokenRef.current = null;
          setUser(null);
          setNeedsLogin(invitation?.account_exists ?? false);
          if (user !== null) {
            setSessionExpired(true);
            return;
          }
        } else {
          csrfTokenRef.current = currentSession.csrf_token;
          currentUser = currentSession.user;
          setUser(currentSession.user);
        }
        const body = currentUser === null ? { token, password, ...(valueOf(form, "name") ? { name: valueOf(form, "name") } : {}) } : { token };
        const session = unwrap(await api.POST("/auth/invitations/accept", { body, signal: source.signal }));
        if (!isCurrent()) return;
        csrfTokenRef.current = session.csrf_token;
        tokenAction.forget();
        announce({ type: "access_changed" });
        window.location.assign(new URL("/", window.location.origin).href);
      } catch (error) {
        if (isCurrent() && error instanceof ApiError && error.code === "login_required") setNeedsLogin(true);
        throw error;
      }
    });
  };

  const signOut = () => void logout.run(async () => {
    if (!source.isCurrent()) return;
    const result = await api.POST("/auth/logout", { signal: source.signal });
    // An expired cookie is already signed out. Other failures, including
    // 503, leave the current form and session state available for retry.
    if (result.response.status !== 401) unwrap(result);
    if (!source.isCurrent()) return;
    csrfTokenRef.current = null;
    setUser(null);
    setNeedsLogin(invitation?.account_exists ?? false);
    setSessionExpired(false);
    announce({ type: "logout" });
  });

  if (tokenAction.token === null) return <MissingToken ready={tokenAction.ready} />;
  if (invitation === null) return <section className={authPanel}>
    <p className="text-sm text-text-secondary">Откройте приглашение, чтобы увидеть организацию и адрес получателя.</p>
    <AuthFeedback action={action} message={tokenAction.message} />
    <button type="button" onClick={lookup} className={authButton} disabled={action.pending || action.remaining > 0}>Открыть приглашение</button>
  </section>;
  const isBlocked = action.pending || action.remaining > 0 || login.pending || logout.pending;
  return <section className={authPanel}>
    <h2 className="text-lg font-semibold">{invitation.organization_name}</h2>
    <p className="break-words text-sm">Получатель: <strong>{invitation.email_display}</strong></p>
    {invitation.email_display !== invitation.email && <p className="break-all text-sm text-text-secondary">адрес отправки: {invitation.email}</p>}
    <p className="text-sm text-text-secondary">Роль: {roles[invitation.role]}. Ссылка действует до {formatDateTime(invitation.expires_at, "UTC", { withZone: true })}.</p>
    {user !== null && <div className="flex flex-col gap-3 text-sm">
      <p>Вы вошли как {user.email}. Если это другой адрес, выйдите и войдите под адресом получателя.</p>
      <button type="button" onClick={signOut} className={secondaryButtonClass} disabled={isBlocked || logout.remaining > 0}>Выйти и сменить аккаунт</button>
      <AuthFeedback action={logout} />
    </div>}
    {sessionExpired && <p role="status" className="text-sm">Сессия завершена. Продолжите в форме ниже.</p>}
    {needsLogin && user === null ? <form onSubmit={signIn} className="flex flex-col gap-4">
      <p className="text-sm">Войдите под адресом получателя, затем примите приглашение.</p>
      <AuthField label="Email" name="email" {...EMAIL_INPUT_PROPS} autoComplete="username" value={invitation.email} readOnly />
      <AuthField label="Пароль" name="password" type="password" autoComplete="current-password" required error={login.fieldError("password")} />
      <AuthFeedback action={login} />
      <button className={authButton} disabled={isBlocked || login.remaining > 0}>Войти для принятия приглашения</button>
    </form> : <form onSubmit={accept} className="flex flex-col gap-4">
      {user === null && <>
        <AuthField label="Имя (необязательно)" name="name" autoComplete="name" maxLength={100} error={action.fieldError("name")} />
        <AuthField label="Новый пароль" name="password" type="password" autoComplete="new-password" required hint={PASSWORD_HINT} error={action.fieldError("password")} />
        <AuthField label="Повторите пароль" name="confirm_password" type="password" autoComplete="new-password" required error={mismatch ? "Пароли не совпадают" : undefined} />
      </>}
      <button className={authButton} disabled={isBlocked}>Принять приглашение</button>
    </form>}
    <AuthFeedback action={action} message={tokenAction.message} />
    <Link prefetch={false} href="/" className="text-sm underline">Перейти в кабинет</Link>
  </section>;
}
