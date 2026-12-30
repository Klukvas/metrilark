"use client";

import Link from "next/link";

import { GoogleMark } from "@/components/auth/google-mark";
import { secondaryButtonClass } from "@/components/controls";
import { actionErrorText } from "@/lib/actions/messages";
import type { StepUpMethod } from "@/lib/actions/step-up-method";
import { googleErrorText } from "@/lib/auth/google-texts";
import { useGoogleStart } from "@/lib/auth/use-google-start";

function ConfirmWithGoogle() {
  const google = useGoogleStart("step_up", () => `${window.location.pathname}${window.location.search}`);
  const error = google.action.error;
  return <div className="flex flex-col gap-4">
    <p className="text-sm text-text-secondary">У аккаунта нет пароля. Подтвердите действие через Google, затем вернитесь и повторите его: введённое на этой странице не сохранится.</p>
    {error === null ? null : <p role="alert" className="text-sm text-danger">{googleErrorText(error, "step_up") ?? actionErrorText(error)}</p>}
    <button type="button" data-autofocus onClick={google.start} disabled={google.disabled} className={`${secondaryButtonClass} gap-3`}>
      <GoogleMark />
      Подтвердить через Google
    </button>
  </div>;
}

/** The step-up of an account that cannot confirm with a password (ADR-0014 п. 8). */
export function StepUpWithoutPassword({ method }: { readonly method: Exclude<StepUpMethod, "password"> }) {
  if (method === "google") return <ConfirmWithGoogle />;
  return <div className="flex flex-col gap-4">
    <p className="text-sm">Подтвердить действие сейчас нечем. Восстановите доступ по email и задайте пароль.</p>
    <Link prefetch={false} href="/recovery" className={`${secondaryButtonClass} self-start`}>Восстановить доступ</Link>
  </div>;
}
