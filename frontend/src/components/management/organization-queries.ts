"use client";

import { useQuery } from "@tanstack/react-query";

import { unwrap } from "@/lib/api/client";
import { guardEpoch } from "@/lib/query/epoch";
import { useServices } from "@/lib/services";
import { formatDateTime } from "@/lib/time/format";

export function useOrganizations() {
  const { api, epoch } = useServices();
  return useQuery({
    queryKey: ["organizations"],
    queryFn: guardEpoch(epoch, async (signal) => unwrap(await api.GET("/v1/orgs", { signal }))),
  });
}

export const DELETION_WARNING = "Данные перестанут быть доступны сразу. В течение 7 дней удаление можно отменить. Затем данные удаляются из рабочих систем в течение 48 часов, из зашифрованных резервных копий — не позже чем через 35 дней. Копии используются только для восстановления после аварии; при восстановлении удаление применяется повторно до открытия доступа. Ранее скачанные экспорты отозвать нельзя. Сайт перестаёт передавать события в течение минуты; принятые за эту минуту события будут удалены вместе с проектом или сохранены, если вы отмените удаление";

export const ORGANIZATION_TRIAL_TEXT = {
  available: "Пробный период: 100 тысяч событий на 30 дней. Он начнётся при создании первого проекта, если создать его в течение 30 дней после организации.",
  unavailable: "Организация будет создана без пробного периода. Приём событий начнётся только после оформления подписки.",
} as const;

export function formText(data: FormData, name: string): string {
  const value = data.get(name);
  return typeof value === "string" ? value : "";
}

/** A moment of the organization's own events (a key, an invitation): UTC, said once at the end. */
export const formatEventTime = (value: string): string => formatDateTime(value, "UTC", { withZone: true });
