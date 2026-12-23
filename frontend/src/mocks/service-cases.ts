import { auditCases } from "../../fixtures/dto/audit";
import { exportCases } from "../../fixtures/dto/exports";
import { propertyDeletionCases } from "../../fixtures/dto/property-deletions";
import { heldPropertyKeys } from "../../fixtures/dto/property-keys";
import { realtimeCases } from "../../fixtures/dto/realtime";
import { cookie, response } from "./state";

/**
 * `mlk_service_case=<id>[,<id>…]` (4-13 S2): each chosen success case of the
 * service screens' DTO files — exports, realtime, audit, key deletions and the
 * held registry — answers its own operation exactly as in the fixture, so a
 * screen can be drawn in every state without walking the mock through it.
 * Error cases come through `mlk_report_error` (`error-cases.ts`).
 */

export const SERVICE_CASE_COOKIE = "mlk_service_case";

export interface ServiceCase {
  readonly id: string;
  readonly operation: string;
  readonly status: number;
  readonly response: unknown;
}

export const serviceCases: readonly ServiceCase[] = [
  ...exportCases,
  ...realtimeCases.map((item) => ({ ...item, operation: "getRealtimeReport", status: 200 })),
  ...auditCases.map((item) => ({ id: item.id, operation: "listAuditEvents", status: 200, response: item.response })),
  ...propertyDeletionCases,
  { id: "property-keys-held", operation: "listPropertyKeys", status: 200, response: heldPropertyKeys },
];

export function chosenServiceCase(operation: string): Response | null {
  const ids = decodeURIComponent(cookie(SERVICE_CASE_COOKIE) ?? "").split(",").filter((id) => id !== "");
  const found = serviceCases.find((item) => item.operation === operation && ids.includes(item.id));
  return found === undefined ? null : response(found.status, found.response);
}
