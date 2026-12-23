"use client";

import { useState } from "react";

import { formatEventTime } from "@/components/management/organization-queries";
import { ActionFeedback, buttonClass, Dialog, primaryButtonClass } from "@/components/management/ui";
import { useAction } from "@/lib/actions/use-action";
import { rotatePublicId, type Environment } from "@/lib/integration/public-id";
import type { ProjectRef } from "@/lib/query/keys";
import { useServices } from "@/lib/services";

/**
 * Rotation of an environment's public id, shared by the project settings
 * (эталон `auth-keys`) and the connection screen. The previous id keeps
 * working for 24 hours (ADR-0004 п. 9); a second rotation within them ends it
 * at once. Only owner and admin rotate: callers render `PublicIdRotation`
 * only for them.
 */

export function PreviousPublicId({ environment }: { readonly environment: Environment }) {
  const previous = environment.previous_public_id;
  return previous ? <p className="break-all text-sm tabular-nums">Предыдущий: {previous.public_id}; действует до {formatEventTime(previous.valid_until)}.</p> : null;
}

/** The rotate button and its confirmation dialog; the answer replaces the environment in the cached list. */
export function PublicIdRotation({ project, environment }: { readonly project: ProjectRef; readonly environment: Environment }) {
  const services = useServices();
  const action = useAction();
  const [confirming, setConfirming] = useState(false);
  const scope = { ...project, environment: environment.name };
  const previous = environment.previous_public_id;
  return <>
    <button className={buttonClass} onClick={() => setConfirming(true)}>Сменить публичный идентификатор</button>
    {confirming && <Dialog title={`Сменить идентификатор ${environment.name}?`} onClose={() => setConfirming(false)}>
      <p>Обновите публичный идентификатор в установленных браузерных трекерах. Текущий идентификатор будет действовать ещё 24 часа после смены.</p>
      {previous && <p className="mt-3 break-all">Предыдущий идентификатор {previous.public_id} сразу перестанет действовать.</p>}
      <ActionFeedback action={action} />
      <button className={primaryButtonClass} disabled={action.pending || action.remaining > 0} onClick={() => void action.run(async () => { await rotatePublicId(services, scope); setConfirming(false); })}>Подтвердить смену идентификатора</button>
    </Dialog>}
  </>;
}
