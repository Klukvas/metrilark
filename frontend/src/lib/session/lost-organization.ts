import { parseOrganizationId } from "@/lib/url/ids";

/**
 * Where a 403 `not_member` ends. Nothing about the lost organization is kept
 * past the cache wipe: not its name, not even its id; the page says «эта
 * организация» and the wipe stays complete.
 */
export const NO_ACCESS_PATH = "/no-access";

/** The organization of `/o/<valid organization id>/…`, or null off an organization page. */
export function organizationIdOfPath(path: string | undefined): string | null {
  const match = /^\/o\/([^/?#]+)/.exec(path ?? "");
  return match?.[1] === undefined ? null : parseOrganizationId(match[1]);
}

/** True for `/o/<valid organization id>/…`: only then is there an organization to have lost. */
export function isOrganizationPath(path: string | undefined): boolean {
  return organizationIdOfPath(path) !== null;
}
