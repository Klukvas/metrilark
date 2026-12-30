"use client";

import { createContext, use, useCallback, useEffect, useMemo, useRef, useState, type ReactNode } from "react";

import { programmaticFocusClass } from "@/components/controls";
import { LiveRegion } from "@/components/live-region";
import { Dialog, Field, primaryButtonClass } from "@/components/management/ui";
import { actionErrorText } from "@/lib/actions/messages";
import { useStepUpMethod } from "@/lib/actions/step-up-method";
import { StepUpWithoutPassword } from "@/lib/actions/step-up-without-password";
import { useCooldown } from "@/lib/actions/use-cooldown";
import { waitText } from "@/lib/actions/wait-text";
import { unwrap } from "@/lib/api/client";
import { ApiError, accessLossOf } from "@/lib/api/errors";
import { useServices } from "@/lib/services";

interface Challenge {
  readonly retry: () => Promise<void>;
  readonly cancel: () => void;
}
interface StepUp {
  readonly request: (challenge: Challenge) => () => void;
}
const StepUpContext = createContext<StepUp | null>(null);

export function useStepUp(): StepUp {
  const context = use(StepUpContext);
  if (context === null) throw new Error("Step-up provider is missing");
  return context;
}

export function StepUpProvider({ children }: { readonly children: ReactNode }) {
  // Passwords and the pending operation never enter a Query/Mutation cache.
  const challenge = useRef<Challenge | null>(null);
  const challengeGeneration = useRef(0);
  const [open, setOpen] = useState(false);
  const [generation, setGeneration] = useState(0);
  const cancel = useCallback(() => {
    const current = challenge.current;
    challenge.current = null;
    setOpen(false);
    current?.cancel();
  }, []);
  const request = useCallback((next: Challenge) => {
    challenge.current?.cancel();
    challenge.current = next;
    challengeGeneration.current += 1;
    setGeneration(challengeGeneration.current);
    setOpen(true);
    return () => { if (challenge.current === next) cancel(); };
  }, [cancel]);
  const context = useMemo(() => ({ request }), [request]);
  const retry = async () => {
    const current = challenge.current;
    const retryGeneration = challengeGeneration.current;
    challenge.current = null;
    await current?.retry();
    // A newer challenge may already be retrying (and have cleared the ref).
    // Only this generation's completion may close its dialog.
    if (challengeGeneration.current === retryGeneration && challenge.current === null) setOpen(false);
  };
  return <StepUpContext value={context}>{children}{open ? <StepUpDialog key={generation} onClose={cancel} onRetry={retry} /> : null}</StepUpContext>;
}

function StepUpDialog({ onClose, onRetry }: { readonly onClose: () => void; readonly onRetry: () => Promise<void> }) {
  const { api, loseAccess } = useServices();
  const method = useStepUpMethod();
  const [password, setPassword] = useState("");
  const [ready, setReady] = useState(false);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<unknown>(null);
  const [blockedUntil, setBlockedUntil] = useState(0);
  const lock = useRef(false);
  const retryButtonRef = useRef<HTMLButtonElement>(null);
  // The password form is replaced by «Повторить»: focus follows, instead of dropping to the page.
  useEffect(() => { if (ready) retryButtonRef.current?.focus(); }, [ready]);
  const retry = async () => {
    if (lock.current) return;
    lock.current = true; setBusy(true);
    try { await onRetry(); }
    finally { lock.current = false; setBusy(false); }
  };
  const confirm = async () => {
    if (lock.current || Date.now() < blockedUntil) return;
    lock.current = true; setBusy(true); setError(null);
    try {
      unwrap(await api.POST("/auth/reauth", { body: { password } }));
      setPassword(""); setReady(true);
    } catch (caught) {
      setError(caught);
      if (caught instanceof ApiError && (caught.status === 503 || caught.status === 429)) {
        const until = Date.now() + (caught.status === 503 ? Math.min(caught.retryAfterMs, 60_000) : caught.retryAfterMs);
        setBlockedUntil(until);
      }
      const loss = accessLossOf(caught);
      if (loss !== null) loseAccess(loss);
    } finally { lock.current = false; setBusy(false); }
  };
  return <Dialog title="Подтвердите действие" onClose={() => { if (!ready || !lock.current) onClose(); }}>
    <LiveRegion message={busy ? (ready ? "Повторяем действие…" : "Проверяем пароль…") : ready ? "Пароль принят." : ""} />
    {ready ? <div className="flex flex-col gap-4"><p>Пароль подтверждён. Повторите исходное действие.</p><button ref={retryButtonRef} type="button" className={`${primaryButtonClass} ${programmaticFocusClass}`} aria-disabled={busy || undefined} onClick={() => void retry()}>{busy ? "Повторяем…" : "Повторить"}</button></div> : method !== "password" ? <StepUpWithoutPassword method={method} /> : <form className="flex flex-col gap-4" onSubmit={(event) => { event.preventDefault(); void confirm(); }}>
      <p className="text-sm text-text-secondary">Для этого действия нужен ваш текущий пароль.</p>
      <Field label="Пароль" name="password" type="password" autoComplete="current-password" required data-autofocus value={password} onChange={(event) => setPassword(event.target.value)} />
      {error === null ? null : <p role="alert" className="text-sm text-danger">{actionErrorText(error)}</p>}
      <StepUpSubmit busy={busy} blockedUntil={blockedUntil} />
    </form>}
  </Dialog>;
}

// A separate timer keeps announcements steady while the numeric countdown changes.
function StepUpSubmit({ busy, blockedUntil }: { readonly busy: boolean; readonly blockedUntil: number }) {
  const remaining = useCooldown(blockedUntil);
  return <><button type="submit" className={primaryButtonClass} aria-disabled={busy || remaining > 0 || undefined}>{busy ? "Проверяем…" : "Подтвердить"}</button>{remaining > 0 ? <div><p role="status">Подождите перед повтором.</p><p aria-live="off" className="tabular-nums text-sm">Осталось {waitText(remaining)}.</p></div> : null}</>;
}

