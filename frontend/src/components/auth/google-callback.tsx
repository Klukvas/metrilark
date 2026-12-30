"use client";

import Link from "next/link";
import { useEffect, useRef, useState } from "react";

import { AuthFeedback, authLink, authPanel } from "@/components/auth/ui";
import { useAction } from "@/lib/actions/use-action";
import { unwrap } from "@/lib/api/client";
import type { components } from "@/lib/api/schema.gen";
import { takeGoogleAnswer, type GoogleAnswer } from "@/lib/auth/google-answer";
import { googleErrorText } from "@/lib/auth/google-texts";
import { useServices } from "@/lib/services";
import { announce } from "@/lib/session/broadcast";
import { returnUrlWithin, safeReturnPath } from "@/lib/session/return-address";

type Completed = components["schemas"]["GoogleCompleted"];
type CodeAnswer = Extract<GoogleAnswer, { kind: "code" }>;

/** The answer is read once: StrictMode replays effects, and the address is already clean by then. */
function useGoogleAnswer(): GoogleAnswer | null {
  const [answer, setAnswer] = useState<GoogleAnswer | null>(null);
  const captured = useRef<GoogleAnswer | null>(null);
  useEffect(() => {
    captured.current ??= takeGoogleAnswer(window.location, window.history);
    const value = captured.current;
    // Server and hydration output stay identical.
    queueMicrotask(() => setAnswer(value));
  }, []);
  return answer;
}

function StartAgain() {
  return <>
    <Link prefetch={false} href="/login" className={authLink}>Вернуться ко входу</Link>
    <Link prefetch={false} href="/account" className={authLink}>Открыть «Аккаунт»</Link>
  </>;
}

function Stopped({ text }: { readonly text: string }) {
  return <div className={authPanel}>
    <p role="alert" className="text-sm">{text}</p>
    <StartAgain />
  </div>;
}

/** M5: the answer is the same for a taken and a free address, and says how to connect Google afterwards. */
function ConfirmationSent() {
  return <div role="status" className="flex flex-col gap-3">
    <h2 className="text-lg font-bold">Проверьте почту</h2>
    <p className="text-base">Мы отправили письмо на адрес вашего аккаунта Google. Откройте ссылку из письма.</p>
    <p className="text-sm text-text-secondary">Потом войдите с паролем и подключите Google в разделе «Аккаунт».</p>
  </div>;
}

/** A step-up cannot resume the action it interrupted: the page it lived on was left for Google. */
function Reauthenticated({ returnTo }: { readonly returnTo: string }) {
  return <div className={authPanel}>
    <p role="status" className="text-base">Действие подтверждено через Google. Вернитесь и повторите его.</p>
    <a href={safeReturnPath(returnTo)} className={authLink}>Вернуться</a>
  </div>;
}

/** One POST per answer: the code works once. */
function CompleteSignIn({ answer }: { readonly answer: CodeAnswer }) {
  const { api, csrfTokenRef } = useServices();
  const action = useAction();
  const [completed, setCompleted] = useState<Completed | null>(null);
  const isSent = useRef(false);
  const { run } = action;
  useEffect(() => {
    if (isSent.current) return;
    isSent.current = true;
    void run(async () => {
      const result = unwrap(await api.POST("/auth/google/complete", { body: { code: answer.code, state: answer.state } }));
      if (result.outcome === "signed_in" && result.session !== undefined) {
        csrfTokenRef.current = result.session.csrf_token;
        announce({ type: "access_changed" });
      }
      if (result.outcome === "signed_in" || result.outcome === "linked") {
        window.location.replace(returnUrlWithin(safeReturnPath(result.return_to), window.location.origin));
      }
      setCompleted(result);
    });
  }, [run, api, csrfTokenRef, answer]);
  if (completed?.outcome === "confirmation_sent") return <ConfirmationSent />;
  if (completed?.outcome === "reauthenticated") return <Reauthenticated returnTo={completed.return_to} />;
  return <div className={authPanel}>
    {completed !== null && <p role="status" className="text-sm">Открываем кабинет…</p>}
    <AuthFeedback action={action} message={googleErrorText(action.error, "complete")} />
    {action.error != null && <StartAgain />}
  </div>;
}

export function GoogleCallback() {
  const answer = useGoogleAnswer();
  if (answer === null) return <p role="status" className="text-sm text-text-secondary">Выполняется…</p>;
  if (answer.kind === "denied") return <Stopped text="Вход через Google отменён." />;
  if (answer.kind === "missing") return <Stopped text="Этот вход уже завершён или устарел. Начните заново." />;
  return <CompleteSignIn answer={answer} />;
}
