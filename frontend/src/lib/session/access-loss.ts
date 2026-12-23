import type { QueryClient } from "@tanstack/react-query";

import type { components } from "@/lib/api/schema.gen";
import { resetClientData, type CacheEpoch } from "@/lib/query/epoch";
import { queryKeys } from "@/lib/query/keys";
import type { SessionNotice } from "@/lib/session/broadcast";
import { isOrganizationPath, NO_ACCESS_PATH, organizationIdOfPath } from "@/lib/session/lost-organization";
import { loginPathFor } from "@/lib/session/return-address";

/**
 * Why the client drops everything it holds (ADR-0003 п. 6, решение 0-14):
 * - `session_ended` — 401 or logout: go to the login page;
 * - `not_member` — 403 `not_member`: the organization is gone for this user;
 * - `access_changed` — `authz_version` moved: roles or memberships changed.
 * 403 `insufficient_role`, 404 and 409 are failures of one request and never
 * reach this path.
 */
export type AccessLossReason = "session_ended" | "not_member" | "access_changed";

type CurrentSession = components["schemas"]["CurrentSession"];

export interface AccessLossDeps {
  readonly queryClient: QueryClient;
  readonly epoch: CacheEpoch;
  /** Full navigation: also empties the router cache and any in-memory state. */
  readonly navigate: (path: string) => void;
  readonly announce: (notice: SessionNotice) => void;
  /** The page the user is on (path and query): the login page returns here after sign-in. */
  readonly currentPath?: string;
  /** True when this tab got 403 `not_member` for exactly this organization. */
  readonly isDeniedOrganization?: (organizationId: string) => boolean;
}

export interface AccessLossOptions {
  readonly fromOtherTab: boolean;
  /** From another tab's notice: the organization that tab found gone. */
  readonly lostOrganizationId?: string;
}

const DESTINATION: Readonly<Record<AccessLossReason, string>> = {
  session_ended: "/login",
  not_member: "/",
  access_changed: "/",
};

/**
 * A lost organization ends on its own «Нет доступа» page, never on `/`: `/`
 * opens the first organization, which can answer 403 too and loop. Nothing is
 * read or stored about the organization first: the client wipe stays complete.
 * Off an organization page there is nothing lost to show and `/` is the way out.
 */
function lostOrganizationDestination(deps: AccessLossDeps): string {
  return isOrganizationPath(deps.currentPath) ? NO_ACCESS_PATH : DESTINATION.not_member;
}

/** True when the fresh session in the cache no longer lists the organization. */
function isGoneFromSession(deps: AccessLossDeps, organizationId: string): boolean {
  const session = deps.queryClient.getQueryData<CurrentSession>(queryKeys.session());
  return session !== undefined && !session.organizations.some((organization) => organization.id === organizationId);
}

/**
 * A removal reaches an open tab two ways — a 403 `not_member` or a session
 * answer with a new `authz_version` — and the tab acts on whichever comes
 * first. When that fresh session no longer lists the organization of the open
 * page, the change is the same loss and ends on «Нет доступа» as well: `/`
 * would drop a person removed from their only organization on the create form
 * with no word about it. Only membership is checked, before the wipe; nothing
 * about the organization is kept.
 */
function changedAccessDestination(deps: AccessLossDeps): string {
  const organizationId = organizationIdOfPath(deps.currentPath);
  return organizationId !== null && isGoneFromSession(deps, organizationId) ? NO_ACCESS_PATH : DESTINATION.access_changed;
}

/**
 * Another tab's notice arrives with this tab's older session, which proves
 * nothing; only the organization that tab named as gone, compared with this
 * tab's own page, decides. Synchronous: the wipe follows with nothing between.
 */
function heardChangeDestination(deps: AccessLossDeps, lostOrganizationId: string | undefined): string {
  const organizationId = organizationIdOfPath(deps.currentPath);
  return organizationId !== null && organizationId === lostOrganizationId ? NO_ACCESS_PATH : DESTINATION.access_changed;
}

function destinationOf(reason: AccessLossReason, deps: AccessLossDeps, options: AccessLossOptions): string {
  if (reason === "not_member") return lostOrganizationDestination(deps);
  if (reason !== "access_changed") return DESTINATION[reason];
  return options.fromOtherTab ? heardChangeDestination(deps, options.lostOrganizationId) : changedAccessDestination(deps);
}

/**
 * The open page's organization, named to other tabs only on evidence that it
 * is that one which is gone: a 403 `not_member` for it, or a fresh session
 * without it. A denial of another organization, met on this page, names none.
 */
function provenLostOrganization(reason: AccessLossReason, deps: AccessLossDeps): string | null {
  const organizationId = organizationIdOfPath(deps.currentPath);
  if (organizationId === null) return null;
  if (reason === "not_member") return deps.isDeniedOrganization?.(organizationId) === true ? organizationId : null;
  return reason === "access_changed" && isGoneFromSession(deps, organizationId) ? organizationId : null;
}

function noticeOf(reason: AccessLossReason, deps: AccessLossDeps): SessionNotice {
  if (reason === "session_ended") return { type: "logout" };
  const lostOrganizationId = provenLostOrganization(reason, deps);
  return lostOrganizationId === null ? { type: "access_changed" } : { type: "access_changed", lostOrganizationId };
}

export async function handleAccessLoss(
  reason: AccessLossReason,
  deps: AccessLossDeps,
  options: AccessLossOptions = { fromOtherTab: false },
): Promise<void> {
  const destination = destinationOf(reason, deps, options);
  // Decided before the wipe: the wipe drops the session the evidence is read from.
  const notice = options.fromOtherTab ? null : noticeOf(reason, deps);
  await resetClientData(deps.queryClient, deps.epoch);
  if (notice !== null) {
    deps.announce(notice);
  }
  deps.navigate(reason === "session_ended" ? loginPathFor(deps.currentPath) : destination);
}

/**
 * Tracks `authz_version` from successive session answers. Returns true when
 * it changed since the last answer; the first answer only sets the baseline.
 */
export function createAuthzTracker(): (authzVersion: number) => boolean {
  let known: number | null = null;
  return (authzVersion) => {
    const changed = known !== null && known !== authzVersion;
    known = authzVersion;
    return changed;
  };
}
