import type { components } from "@/lib/api/schema.gen";
import input from "@fixtures/dto/exports.json";

/**
 * The 4-06 export DTO cases (contract JSON shared with Rust): every job state
 * and `error_code` (`getExport`), a page of `listExports` and the 202 of
 * `createExport`. `context.stored` describes the database row and stays out:
 * the screens see only the response.
 */

type Schemas = components["schemas"];
export type ExportJob = Schemas["ExportJob"];

export interface ExportCase {
  readonly id: string;
  readonly title: string;
  readonly operation: "getExport" | "listExports" | "createExport";
  readonly status: number;
  readonly response: unknown;
}

export const exportCases: readonly ExportCase[] = input.cases.map((item) => ({
  id: item.id, title: item.title, operation: item.operation as ExportCase["operation"], status: item.status, response: item.response,
}));

function caseOf(id: string, operation: ExportCase["operation"]): ExportCase {
  const found = exportCases.find((item) => item.id === id);
  if (found?.operation !== operation) throw new Error(`The export fixture ${id} is not a ${operation} case`);
  return found;
}

export const exportJobOf = (id: string): ExportJob => caseOf(id, "getExport").response as ExportJob;
export const exportsPage = caseOf("exports-page", "listExports").response as Schemas["ExportJobPage"];
export const createdExport = caseOf("export-created", "createExport").response as ExportJob;

/** Every job of a `getExport` case, newest first (ids are time-ordered TypeIDs). */
export const exportJobs: readonly ExportJob[] = exportCases
  .filter((item) => item.operation === "getExport")
  .map((item) => item.response as ExportJob)
  .sort((left, right) => right.id.localeCompare(left.id));
