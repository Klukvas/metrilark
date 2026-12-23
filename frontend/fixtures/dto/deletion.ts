import type { components } from "@/lib/api/schema.gen";

import { mockSession } from "./session";
import { LIFECYCLE_ORG_ID, LIFECYCLE_PROJECT_ID } from "./lifecycle";

type Schemas = components["schemas"];
type Deletion = Schemas["Deletion"];

/**
 * Deletion resources of the 4-05 deletion UI (R6): the contract corpus has no
 * `deletion.json`, so these are local copies typed by `schema.gen.ts` — the
 * typecheck checks their shape. Dates are fixed relative to `DELETION_NOW`;
 * tests pin the clock to it, so «до purge_after» is decided the same way.
 */

export const DELETION_NOW = "2026-11-14T10:00:00Z";
const REQUESTED_AT = "2026-11-12T10:00:00Z";
const PURGE_AFTER = "2026-11-19T10:00:00Z";

const byUser: Schemas["ActorRef"] = { kind: "user", user_id: mockSession.user.id, name: mockSession.user.name ?? null, user_deleted: false };

const organizationTarget: Deletion["target"] = { type: "organization", id: LIFECYCLE_ORG_ID };
const projectTarget: Deletion["target"] = { type: "project", id: LIFECYCLE_PROJECT_ID };

const scheduled = (target: Deletion["target"]): Deletion => ({
  target, state: "deleting.scheduled", requested_at: REQUESTED_AT, requested_by: byUser, purge_after: PURGE_AFTER,
  cancel_pending_at: null, fenced_at: null, live_purge_deadline: null, completed_at: null, backups_expire_by: null,
});

export const deletionCases = {
  /** Requested by a user, inside the 7-day window: cancellable. */
  organizationScheduled: scheduled(organizationTarget),
  projectScheduled: scheduled(projectTarget),
  /** A cancel answered 503: the deletion is postponed by 72 h and the cancel must be repeated. */
  organizationCancelPending: { ...scheduled(organizationTarget), cancel_pending_at: "2026-11-13T09:00:00Z", purge_after: "2026-11-22T10:00:00Z" },
  /** Past the fence: no cancel; data leaves the working stores by `live_purge_deadline`. */
  projectFenced: { ...scheduled(projectTarget), state: "deleting.fenced", fenced_at: "2026-11-19T10:05:00Z", live_purge_deadline: "2026-11-21T10:05:00Z" },
  /** Purged, being verified: the last backup with the data expires by `backups_expire_by`. */
  organizationVerifying: {
    ...scheduled(organizationTarget), state: "deleting.verifying", fenced_at: "2026-11-19T10:05:00Z",
    live_purge_deadline: "2026-11-21T10:05:00Z", backups_expire_by: "2026-12-25T10:05:00Z",
  },
  /** The automatic deletion of an unpaid organization: its cancel is «Сохранить данные». */
  organizationSystem: { ...scheduled(organizationTarget), requested_by: { kind: "system" } },
} as const satisfies Readonly<Record<string, Deletion>>;
