import type { components } from "@/lib/api/schema.gen";
import { utcDateTime } from "@/lib/billing/billing-format";

/**
 * The cancel rule and texts for the short `deletion` of a session or project
 * list (ADR-0007). No requests live here, so the shell banner and the project
 * list can use it without reading the deletion endpoints.
 */

type DeletionSummary = components["schemas"]["DeletionSummary"];

/** Scheduled and `purge_after` still ahead. */
export const isSummaryCancellable = (
  deletion: Pick<DeletionSummary, "state" | "purge_after">,
  now: number,
): boolean =>
  deletion.state === "deleting.scheduled" &&
  now < Date.parse(deletion.purge_after);

export const cancelUntilText = (until: string): string =>
  `Отменить удаление можно до ${utcDateTime(until)}.`;
export const CANCEL_CLOSED_TEXT = "Отменить удаление уже нельзя.";
export const CANCEL_UNFINISHED_FACT_TEXT = "Предыдущая отмена не завершена.";
export const CANCEL_UNFINISHED_TEXT =
  "Предыдущая отмена не завершена — повторите её.";

/**
 * An organization in `deleting.*` answers 409 `organization_deleting` on its
 * project list and portfolio. Once the cancel is closed (fenced, purging,
 * verifying, or `purge_after` passed) the data is on its way out for good:
 * the page says so instead of showing a report error (QA Н-11).
 */
export const isOrganizationDataClosed = (
  deletion: Pick<DeletionSummary, "state" | "purge_after"> | null | undefined,
  now: number,
): boolean => {
  if (deletion === null || deletion === undefined) return false;
  // An allowlist: an unknown or non-deleting state is not "data gone".
  if (CANCEL_CLOSED_STATES.has(deletion.state)) return true;
  return (
    deletion.state === "deleting.scheduled" &&
    now >= Date.parse(deletion.purge_after)
  );
};

/** Waiting for deletion with the cancel still open: `deleting.scheduled` and `purge_after` ahead. */
export const isOrganizationWaitingForDeletion = (
  deletion: Pick<DeletionSummary, "state" | "purge_after"> | null | undefined,
  now: number,
): boolean =>
  deletion !== null &&
  deletion !== undefined &&
  isSummaryCancellable(deletion, now);

const CANCEL_CLOSED_STATES: ReadonlySet<string> = new Set([
  "deleting.fenced",
  "deleting.purging",
  "deleting.verifying",
]);

export const ORGANIZATION_DATA_CLOSED_TEXT =
  "Проекты и отчёты организации удаляются и больше недоступны.";

export const ORGANIZATION_WAITS_FOR_DELETION_TEXT =
  "Проекты и отчёты недоступны, пока организация ожидает удаления.";

/** The same two states for pages that are not about projects (team, billing, plan, project management). */
export const ORGANIZATION_DATA_WAITS_TEXT =
  "Данные организации недоступны, пока организация ожидает удаления.";
export const ORGANIZATION_DATA_GONE_TEXT =
  "Данные организации удаляются и больше недоступны.";
/** Same words as `REQUIRED_ROLE_TEXT.organization` in deletion-target.ts, which cannot be imported here (it holds the requests). */
export const ORGANIZATION_CANCEL_OWNER_ONLY_TEXT =
  "Отменить удаление может владелец организации.";

/** lifecycle.md, roles: an organization's deletion is cancelled by its owner (`canChangeDeletion` in deletion-target.ts). */
export const canCancelOrganizationDeletion = (
  role: string | null | undefined,
): boolean => role === "owner";

/** What a person who cannot cancel is told about the deadline: a fact, not an instruction. */
export const cancelDeadlineFactText = (until: string): string =>
  `Срок отмены — до ${utcDateTime(until)}.`;

/**
 * The one sentence about cancelling, for the banner and the state lines of
 * every organization page (QA Н-12): the owner is told what to do and until
 * when; anyone else is told who can cancel and until when, with no
 * instruction addressed to them.
 */
export function organizationCancelHintText(
  deletion: Pick<DeletionSummary, "state" | "purge_after" | "cancel_pending_at">,
  role: string | null | undefined,
  now: number,
): string {
  const isOwner = canCancelOrganizationDeletion(role);
  const parts: string[] = [];
  if (isSummaryCancellable(deletion, now)) {
    parts.push(
      isOwner
        ? cancelUntilText(deletion.purge_after)
        : `${ORGANIZATION_CANCEL_OWNER_ONLY_TEXT} ${cancelDeadlineFactText(deletion.purge_after)}`,
    );
  } else {
    parts.push(CANCEL_CLOSED_TEXT);
  }
  if (deletion.cancel_pending_at) {
    parts.push(isOwner ? CANCEL_UNFINISHED_TEXT : CANCEL_UNFINISHED_FACT_TEXT);
  }
  return parts.join(" ");
}
