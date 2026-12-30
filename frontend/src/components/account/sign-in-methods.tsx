"use client";

import { useState } from "react";

import { GoogleMark } from "@/components/auth/google-mark";
import { AuthFeedback } from "@/components/auth/ui";
import { accountPanelClass, destructiveButtonClass, secondaryButtonClass } from "@/components/controls";
import { useAction } from "@/lib/actions/use-action";
import { unwrap } from "@/lib/api/client";
import { ApiError } from "@/lib/api/errors";
import { GMAIL_RELINK_TEXT, googleErrorText } from "@/lib/auth/google-texts";
import type { SignInMethods, useSignInMethods } from "@/lib/auth/sign-in-methods";
import { useGoogleStart } from "@/lib/auth/use-google-start";
import { useServices } from "@/lib/services";
import { formatDate } from "@/lib/time/format";

const NEEDS_PASSWORD_TEXT = "Чтобы отключить Google, сначала задайте пароль: без него войти в аккаунт будет нечем.";

function ConnectGoogle() {
  const google = useGoogleStart("link", () => "/account");
  return <>
    <p className="text-sm text-text-secondary">Подключите Google, чтобы входить без ввода пароля.</p>
    <AuthFeedback action={google.action} message={googleErrorText(google.action.error)} />
    <button type="button" onClick={google.start} disabled={google.disabled} className={`${secondaryButtonClass} gap-3 self-start`}>
      <GoogleMark />
      Подключить Google
    </button>
  </>;
}

function ConnectedGoogle({ methods, onChanged, onDisconnected }: { readonly methods: SignInMethods; readonly onChanged: () => Promise<void>; readonly onDisconnected: () => void }) {
  const { api } = useServices();
  const action = useAction();
  const disconnect = () => void action.run(async () => {
    unwrap(await api.DELETE("/me/google"));
    onDisconnected();
    await onChanged();
  });
  const isPasswordMissing = action.error instanceof ApiError && action.error.code === "password_required";
  return <>
    <p className="flex flex-wrap items-center gap-2 text-sm">
      <GoogleMark />
      <span className="font-medium">Google подключён</span>
      {methods.google && <span className="text-text-secondary tabular-nums">с {formatDate(methods.google.connected_at, "UTC")}</span>}
    </p>
    <p className="text-sm text-text-secondary">{methods.password ? "После отключения остальные сессии будут завершены." : NEEDS_PASSWORD_TEXT}</p>
    <p className="text-sm text-text-secondary">{GMAIL_RELINK_TEXT}</p>
    <AuthFeedback action={action} message={isPasswordMissing ? NEEDS_PASSWORD_TEXT : googleErrorText(action.error)} />
    <button type="button" onClick={disconnect} disabled={!methods.password || action.pending || action.remaining > 0} className={`${destructiveButtonClass} self-start`}>Отключить Google</button>
  </>;
}

/** Absent while the Google sign-in is off and nothing is connected: the page is then as before. */
export function SignInMethodsSection({ query, onChanged }: { readonly query: ReturnType<typeof useSignInMethods>; readonly onChanged: () => Promise<void> }) {
  const [isDisconnected, setDisconnected] = useState(false);
  const methods = query.data;
  if (methods === undefined) {
    if (!query.isError) return null;
    return <section className={accountPanelClass}>
      <p role="alert" className="text-sm">Не удалось загрузить способы входа.</p>
      <button type="button" onClick={() => void query.refetch()} className={`${secondaryButtonClass} self-start`}>Повторить</button>
    </section>;
  }
  if (methods.google === null && !methods.google_available) return null;
  return <section className={accountPanelClass} aria-labelledby="sign-in-methods-title">
    <h2 id="sign-in-methods-title" className="text-lg font-semibold">Способы входа</h2>
    <p className="text-sm">{methods.password ? "Пароль: задан" : "Пароль: не задан или отключён"}</p>
    {isDisconnected && <p role="status" className="text-sm">Google отключён</p>}
    {methods.google === null
      ? <ConnectGoogle />
      : <ConnectedGoogle methods={methods} onChanged={onChanged} onDisconnected={() => setDisconnected(true)} />}
  </section>;
}
