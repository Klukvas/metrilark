"use client";

import Link from "next/link";

import { useQuery } from "@tanstack/react-query";
import { useState } from "react";

import { AuthFeedback } from "@/components/auth/ui";
import { accountPanelClass, secondaryButtonClass } from "@/components/controls";
import { QueryState } from "@/components/management/ui";
import { useAction } from "@/lib/actions/use-action";
import { unwrap } from "@/lib/api/client";
import { formatDate, formatDateTime, formatDay } from "@/lib/time/format";
import type { components } from "@/lib/api/schema.gen";
import { guardEpoch } from "@/lib/query/epoch";
import { refreshAfterWrite } from "@/lib/query/refresh-after-write";
import { useServices } from "@/lib/services";
import { sessionDeviceLabel } from "@/lib/session/device-label";

type Session = components["schemas"]["UserSession"];
type AccountEvent = components["schemas"]["AccountEvent"];
const eventLabels: Record<AccountEvent["kind"], string> = {
  "login.succeeded": "Вход выполнен", "login.failed": "Неудачный вход", logout: "Выход из аккаунта",
  "session.revoked": "Сессия отозвана", "sessions.revoked_others": "Остальные сессии отозваны",
  "password.changed": "Пароль изменён", "password.disabled": "Вход по паролю отключён",
  "email.changed": "Email изменён", "recovery.completed": "Доступ восстановлен",
  "reauth.succeeded": "Действие подтверждено", "reauth.failed": "Неудачная проверка пароля",
  "google.linked": "Google привязан", "google.unlinked": "Google отвязан",
};

function SessionRow({ session, refresh }: { readonly session: Session; readonly refresh: () => Promise<void> }) {
  const { api, loseAccess } = useServices();
  const action = useAction();
  const deviceLabel = sessionDeviceLabel(session.device_label);
  const revoke = () => void action.run(async () => {
    unwrap(await api.DELETE("/me/sessions/{session_id}", { params: { path: { session_id: session.id } } }));
    if (session.current) loseAccess("session_ended");
    else await refresh();
  });
  return <li className="flex flex-col gap-3 border-b border-border py-4 last:border-0">
    <div className="flex flex-wrap items-center justify-between gap-3">
      <div className="min-w-0 text-sm">
        <p className="break-words font-medium">{deviceLabel}{session.current ? " · Это устройство" : ""}</p>
        <p className="text-text-secondary tabular-nums">Создана: {formatDate(session.created_at, "UTC")}</p>
        <p className="text-text-secondary tabular-nums">Последняя активность: {formatDay(session.last_active_on)}</p>
      </div>
      <button type="button" className={secondaryButtonClass} onClick={revoke} disabled={action.pending || action.remaining > 0} aria-label={`Завершить сессию: ${deviceLabel}${session.current ? ", это устройство" : ""}`}>Завершить сессию</button>
    </div>
    <AuthFeedback action={action} />
  </li>;
}

export function SessionsSection({ userId }: { readonly userId: string }) {
  const { api, epoch, queryClient } = useServices();
  const action = useAction();
  const [revoked, setRevoked] = useState(false);
  const key = ["account", userId, "sessions"] as const;
  const sessions = useQuery({ queryKey: key, retry: false, queryFn: guardEpoch(epoch, async (signal) => unwrap(await api.GET("/me/sessions", { signal }))) });
  const refresh = async () => { await refreshAfterWrite(queryClient, { queryKey: key }); };
  const revokeOthers = () => void action.run(async () => {
    unwrap(await api.POST("/me/sessions/revoke-others"));
    setRevoked(true);
    await refresh();
  });
  return <section className={accountPanelClass} aria-labelledby="sessions-title">
    <h2 id="sessions-title" className="text-lg font-semibold">Сессии</h2>
    <p className="text-sm text-text-secondary">«Выйти везде» завершает все остальные сессии. На этом устройстве вход сохранится. Даты — в UTC.</p>
    <button type="button" onClick={revokeOthers} className={`${secondaryButtonClass} self-start`} disabled={action.pending || action.remaining > 0}>Выйти везде</button>
    {revoked && <p role="status" className="text-sm">Остальные сессии завершены</p>}
    <AuthFeedback action={action} />
    <QueryState query={sessions} isEmpty={sessions.data?.items.length === 0} empty={<p className="text-sm">Активных сессий нет. <Link prefetch={false} href="/login" className="underline">Войти заново</Link></p>}>
      <ul>{sessions.data?.items.map((session) => <SessionRow key={session.id} session={session} refresh={refresh} />)}</ul>
    </QueryState>
  </section>;
}

export function SecurityEventsSection({ userId }: { readonly userId: string }) {
  const { api, epoch } = useServices();
  const [cursors, setCursors] = useState<readonly (string | undefined)[]>([undefined]);
  const cursor = cursors[cursors.length - 1];
  const limit = 25;
  const events = useQuery({
    queryKey: ["account", userId, "security-events", { cursor, limit }], retry: false,
    queryFn: guardEpoch(epoch, async (signal) => unwrap(await api.GET("/me/security-events", { params: { query: { ...(cursor ? { cursor } : {}), limit } }, signal }))),
  });
  return <section className={accountPanelClass} aria-labelledby="events-title">
    <h2 id="events-title" className="text-lg font-semibold">События безопасности</h2>
    <p className="text-sm text-text-secondary">Входы и изменения аккаунта за последние 13 месяцев. Неудачные попытки сгруппированы по часу.</p>
    <QueryState query={events} isEmpty={events.data?.items.length === 0} empty={<p className="text-sm">Событий пока нет. Здесь появятся входы и изменения аккаунта.</p>}>
      <ul>{events.data?.items.map((event) => <li key={event.id} className="flex flex-col gap-1 border-b border-border py-3 text-sm last:border-0">
        <span className="font-medium">{eventLabels[event.kind]}</span>
        <time dateTime={event.at} className="text-text-secondary tabular-nums">{formatDateTime(event.at, "UTC", { withZone: true })}</time>
        {event.device_label && <span className="break-words text-text-secondary">{event.device_label}</span>}
        {event.count !== undefined && event.count > 1 && <span className="text-text-secondary tabular-nums">Попыток: {event.count}</span>}
      </li>)}</ul>
    </QueryState>
    <nav aria-label="Страницы событий" className="flex flex-wrap gap-3">
      <button type="button" className={secondaryButtonClass} disabled={cursors.length <= 1 || events.isFetching} onClick={() => setCursors((current) => current.slice(0, -1))}>Новее</button>
      <button type="button" className={secondaryButtonClass} disabled={!events.data?.next_cursor || events.isFetching} onClick={() => { const next = events.data?.next_cursor; if (next) setCursors((current) => [...current, next]); }}>Ранее</button>
    </nav>
  </section>;
}
