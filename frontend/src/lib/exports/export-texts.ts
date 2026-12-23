import type { components } from "@/lib/api/schema.gen";
import { formatDateTime, formatDay, formatDayRange } from "@/lib/time/format";

/**
 * What the export screen says about a job (4-13 S3). The tables are closed
 * over the contract's enums: a new state, `error_code` or dataset breaks the
 * typecheck here instead of showing a raw code. Times are UTC and say so —
 * the list mixes jobs of projects in different timezones.
 */

type Schemas = components["schemas"];
type ExportJob = Schemas["ExportJob"];
export type ExportState = ExportJob["state"];
export type ExportErrorCode = NonNullable<ExportJob["error_code"]>;
export type ExportDataset = Schemas["ExportRequest"]["datasets"][number];

export const EXPORT_STATE_LABELS = {
  queued: "В очереди",
  running: "Собирается",
  ready: "Готов",
  failed: "Не собран",
  expired: "Файл недоступен",
} as const satisfies Record<ExportState, string>;

/** `failed`: why, and what the user can do; `too_large` must not be repeated as is (4-06, B2-16). */
export const EXPORT_ERROR_TEXTS = {
  timeout: "Экспорт не собрался за 24 часа. Запустите его снова.",
  property_deleted: "Данные ключа свойства, нужного этому экспорту, удалены. Запустите экспорт снова — без этого ключа.",
  account_deleted: "Автор экспорта удалил свой аккаунт, поэтому экспорт остановлен.",
  entity_deleted: "Данные проекта для этого экспорта больше недоступны. Если проект доступен, запустите экспорт снова.",
  too_large: "Файл получился бы больше 1 ГиБ. Сократите период или выберите меньше наборов: повтор с теми же параметрами даст тот же результат.",
  internal_error: "Не удалось собрать экспорт. Запустите его снова.",
} as const satisfies Record<ExportErrorCode, string>;

/** One text for a file past its 7 days and for one destroyed with a deleted key: the user's next step is the same. */
export const EXPORT_EXPIRED_TEXT = "Файл больше недоступен: его срок истёк или данные удалены. Запустите экспорт снова.";
export const EXPORT_NOT_READY_TEXT = "Файл ещё собирается. Скачать его можно, когда экспорт будет готов.";

export const EXPORT_DATASET_LABELS = {
  overview: "Обзор",
  timeseries_day: "Динамика по дням",
  breakdowns: "Разбивки",
  goals: "Цели",
} as const satisfies Record<ExportDataset, string>;

export const EXPORT_DATASETS = Object.keys(EXPORT_DATASET_LABELS) as readonly ExportDataset[];

export const DELETED_PROJECT_LABEL = "Удалённый проект";

const BYTE_UNITS = ["Б", "КБ", "МБ", "ГБ"] as const;
const BYTES_PER_UNIT = 1024;

/** A bare `YYYY-MM-DD` of a request period, written like every other date on the screen. */
export const exportDay = (value: string): string => formatDay(value);
export const exportPeriod = (from: string, to: string): string => formatDayRange(from, to);

export const exportDateTime = (value: string): string => formatDateTime(value, "UTC", { withZone: true });

/** Binary units, as the 1 GiB limit is stated: 1 048 576 bytes are «1 МБ». */
export function formatBytes(bytes: number): string {
  let value = bytes;
  let unit = 0;
  while (value >= BYTES_PER_UNIT && unit < BYTE_UNITS.length - 1) {
    value /= BYTES_PER_UNIT;
    unit += 1;
  }
  const digits = unit === 0 || value >= 10 ? 0 : 1;
  return `${new Intl.NumberFormat("ru-RU", { maximumFractionDigits: digits }).format(value)} ${BYTE_UNITS[unit]}`;
}

/** A `ready` job whose file is still served: `expires_at` in the future. */
export function isDownloadable(job: ExportJob, now: number): boolean {
  return job.state === "ready" && job.expires_at !== null && job.expires_at !== undefined && Date.parse(job.expires_at) > now;
}
