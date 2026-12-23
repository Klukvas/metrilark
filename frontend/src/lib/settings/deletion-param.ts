/** `?deletion=<id>` (4-13 R7): the key deletion the screen follows, kept in the address so a reload finds it again. */
export const DELETION_PARAM = "deletion";

/** Puts the id into the current address without a new history entry. */
export function markDeletion(deletionId: string): void {
  const url = new URL(window.location.href);
  url.searchParams.set(DELETION_PARAM, deletionId);
  window.history.replaceState(window.history.state, "", url);
}
