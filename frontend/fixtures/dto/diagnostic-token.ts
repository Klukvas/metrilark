import type { components } from "@/lib/api/schema.gen";
import ids from "@fixtures/vectors/ids.json";

/**
 * `createDiagnosticToken` answers (4-03 S1, G5): the contract corpus has no
 * fixture of this operation, so the token values are the valid diagnostic
 * token vectors of `vectors/ids.json`, one per environment.
 */

type Schemas = components["schemas"];
type DiagnosticToken = Schemas["DiagnosticToken"];
type EnvironmentName = Schemas["EnvironmentName"];

function vector(id: string): string {
  const found = ids.public_ids.find((item) => item.id === id && item.valid);
  if (found?.normalized === undefined) throw new Error(`The shared identifier vector ${id} is missing`);
  return found.normalized;
}

const TOKEN_VALUES: Readonly<Record<EnvironmentName, string>> = { production: vector("dt-prod"), staging: vector("dt-stg") };

/** The valid token value of an environment's prefix (`mlk_prod_dt_` / `mlk_stg_dt_`). */
export const diagnosticTokenValueOf = (environment: EnvironmentName): string => TOKEN_VALUES[environment];

/** Issued at 10:00, so it lives until 10:15 (`expires_at` = issue + 15 min). */
const tokenOf = (environment: EnvironmentName, sourceClass: DiagnosticToken["source_class"]): DiagnosticToken => ({
  token: diagnosticTokenValueOf(environment), environment, source_class: sourceClass, expires_at: "2026-11-11T10:15:00Z", max_events: 10,
});

export const productionBrowserToken = tokenOf("production", "public_browser");
export const productionServerToken = tokenOf("production", "trusted_server");
export const stagingBrowserToken = tokenOf("staging", "public_browser");
export const stagingServerToken = tokenOf("staging", "trusted_server");
