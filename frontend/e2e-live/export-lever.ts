import { lever } from "./registry-lever";

/** The pause waits up to 60 s for a job that holds a slot now (stand_levers.py, EXPORT_PAUSE_LOCK_TIMEOUT). */
const EXPORT_PAUSE_TIMEOUT_MS = 90_000;

/**
 * 4-13 B3: one superuser session of the stand's PostgreSQL holds both slots
 * of the export runner, so new jobs stay `queued` (and count toward the
 * organization's two at a time) until `resumeExports`. A pause nobody
 * resumes ends by itself after an hour.
 */
export async function pauseExports(): Promise<void> {
  await lever("export-pause", [], "the export runner's slots were not both taken", EXPORT_PAUSE_TIMEOUT_MS);
}

export async function resumeExports(): Promise<void> {
  await lever("export-resume", [], "the export pause could not be ended");
}

/** 4-13 B4: a ready export's week has passed, as the clock would leave it; its file answers 410. */
export async function expireExport(exportId: string): Promise<void> {
  await lever("export-expire", ["--export", exportId], `${exportId} is not a ready export inside its week`);
}
