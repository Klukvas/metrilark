import type { components } from "@/lib/api/schema.gen";
import input from "@fixtures/dto/audit.json";

/**
 * `listAuditEvents` (4-13 S1): the first page with a cursor, the last page
 * (a deleted user, the system, an operator) and an empty journal.
 */

type AuditEventPage = components["schemas"]["AuditEventPage"];

export interface AuditCase {
  readonly id: string;
  readonly title: string;
  readonly cursor: string | null;
  readonly response: AuditEventPage;
}

export const auditCases: readonly AuditCase[] = input.cases.map((item) => ({
  id: item.id, title: item.title, response: item.response as AuditEventPage,
  cursor: "cursor" in item.request ? item.request.cursor : null,
}));

function caseOf(id: string): AuditEventPage {
  const found = auditCases.find((item) => item.id === id);
  if (found === undefined) throw new Error(`The audit fixture ${id} is missing`);
  return found.response;
}

export const auditFirstPage: AuditEventPage = caseOf("audit-first-page");
export const auditLastPage: AuditEventPage = caseOf("audit-last-page");
export const auditEmpty: AuditEventPage = caseOf("audit-empty");
