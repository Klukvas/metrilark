"use client";

import { useEffect, useId, useRef, useState, type FormEvent } from "react";

import { formText } from "@/components/management/organization-queries";
import { ActionFeedback, Dialog, Field, formLayoutClass, inputClass, primaryButtonClass } from "@/components/management/ui";
import { ReadTokenSecret } from "@/components/read-tokens/read-token-secret";
import { useAction } from "@/lib/actions/use-action";
import { unwrap } from "@/lib/api/client";
import { ApiError } from "@/lib/api/errors";
import { StaleEpochError } from "@/lib/query/epoch";
import { DEFAULT_LIFETIME_DAYS, expiresAt, LIFETIME_DAYS, NAME_MAX_LENGTH, readLifetime } from "@/lib/read-tokens/token-rules";
import { useServices } from "@/lib/services";

interface DialogProps {
  readonly organizationId: string;
  readonly onClose: () => void;
  readonly onChanged: () => Promise<void>;
}

/** The secret lives in this component's state only and leaves the page with the dialog. */
export function CreateReadTokenDialog({ organizationId, onClose, onChanged }: DialogProps) {
  const { api, epoch } = useServices();
  const action = useAction();
  const [secret, setSecret] = useState<string | null>(null);
  const [isNameBlank, setNameBlank] = useState(false);
  const mounted = useRef(true);
  const lifetimeId = useId();
  useEffect(() => { mounted.current = true; return () => { mounted.current = false; }; }, []);
  const lifetimeError = action.fieldError("expires_at");
  const submit = (event: FormEvent<HTMLFormElement>) => {
    event.preventDefault();
    const data = new FormData(event.currentTarget);
    const name = formText(data, "name").trim();
    const lifetime = readLifetime(formText(data, "lifetime"));
    // `required` lets a name of spaces through.
    setNameBlank(name === "");
    if (name === "") {
      const field = event.currentTarget.elements.namedItem("name");
      if (field instanceof HTMLInputElement) field.focus();
      return;
    }
    void action.run(async () => {
      const generation = epoch.current();
      let created;
      try {
        created = unwrap(await api.POST("/v1/orgs/{org_id}/read-tokens", { params: { path: { org_id: organizationId } }, body: { name, expires_at: expiresAt(lifetime, Date.now()) } }));
      } catch (error) {
        // Another tab took the last place: the list and the button must show it.
        if (error instanceof ApiError && error.code === "limit_exceeded") await onChanged();
        throw error;
      }
      if (generation !== epoch.current()) throw new StaleEpochError();
      if (mounted.current) setSecret(created.secret);
      // Not awaited: the step-up dialog closes when this returns, and it must close in the
      // same render that shows the secret, or the copy button cannot take the focus.
      void onChanged();
    });
  };
  return <Dialog title={secret === null ? "Новый ключ чтения" : "Сохраните ключ чтения"} onClose={onClose}>
    {secret !== null ? <ReadTokenSecret organizationId={organizationId} secret={secret} onClose={onClose} /> : <form className={formLayoutClass} onSubmit={submit}>
      <Field label="Название ключа" name="name" autoComplete="off" required maxLength={NAME_MAX_LENGTH} data-autofocus error={isNameBlank ? "Заполните поле." : action.fieldError("name")} />
      <div className="flex flex-col gap-1.5">
        <label htmlFor={lifetimeId} className="text-sm font-semibold">Срок действия</label>
        <select id={lifetimeId} className={inputClass} name="lifetime" defaultValue={DEFAULT_LIFETIME_DAYS} aria-invalid={lifetimeError ? true : undefined} aria-describedby={lifetimeError ? `${lifetimeId}-error` : undefined}>
          {LIFETIME_DAYS.map((days) => <option key={days} value={days}>{days} дней</option>)}
        </select>
        {lifetimeError && <p id={`${lifetimeId}-error`} className="text-sm text-danger">{lifetimeError}</p>}
      </div>
      <p className="text-sm text-text-secondary">Ключ появится один раз в этом диалоге. Если закрыть его до завершения запроса, проверьте список и отзовите ключ, который не сохранили.</p>
      <ActionFeedback action={action} operation="createReadToken" />
      <button className={primaryButtonClass} disabled={action.pending || action.remaining > 0}>Создать</button>
    </form>}
  </Dialog>;
}
