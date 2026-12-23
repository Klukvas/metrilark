import { allErrorCases, type ErrorCase } from "../../fixtures/dto/errors";
import { cookie, response } from "./state";

/**
 * The error case chosen for the mock build by `mlk_report_error=<case id>`
 * (4-01 S5). A case of an operation with its own mock route — the 4-02 goals,
 * funnels, registries and settings, the 4-03 environments and diagnostics,
 * the 4-13 exports, key moderation and deletion, audit and realtime —
 * answers that operation only, so a refused
 * save does not also break the list or the reports around it.
 */

export const REPORT_ERROR_COOKIE = "mlk_report_error";

export const OWN_ROUTE_OPERATIONS: ReadonlySet<string> = new Set([
  "listGoals", "createGoal", "updateGoal", "deleteGoal",
  "listFunnels", "createFunnel", "getFunnel", "updateFunnel", "deleteFunnel",
  "listEventNames", "listPropertyKeys", "getProjectSettings", "updateProjectSettings", "updateProject",
  "listEnvironments", "rotatePublicId", "getDiagnostics", "createDiagnosticToken",
  // 4-13 service screens: a refused export or key deletion leaves the reports around it alone.
  "createExport", "listExports", "getExport", "downloadExport",
  "approvePropertyKey", "denyPropertyKey", "requestPropertyDeletion", "getPropertyDeletion",
  "listAuditEvents", "getRealtimeReport",
]);

export function chosenErrorCase(): ErrorCase | undefined {
  const id = cookie(REPORT_ERROR_COOKIE);
  return id === undefined ? undefined : allErrorCases.find((candidate) => candidate.id === decodeURIComponent(id));
}

export const answerOf = (item: ErrorCase): Response => response(item.status, item.response, item.headers);

/** The chosen case's answer when it is a case of exactly this operation. */
export function chosenErrorOf(operation: string): Response | null {
  const item = chosenErrorCase();
  return item?.operation === operation ? answerOf(item) : null;
}
