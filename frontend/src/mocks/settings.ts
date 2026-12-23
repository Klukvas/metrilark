import type { components } from "@/lib/api/schema.gen";
import { z } from "@/lib/validation";
import { MOCK_NOW, mockSettings } from "../../fixtures/dto/auth-management";
import { settingsByDomainCount } from "../../fixtures/dto/project-settings-domains";
import { chosenErrorOf } from "./error-cases";
import { fieldFailure, schemaFailure } from "./field-errors";
import { resolveProject, type MockProjectRoute } from "./project-route";
import { cookie, failure, response, writeState } from "./state";

/**
 * Stage-2 project settings of the mock build (4-02 S1), with the API's
 * optimistic locking: every answer carries `ETag: "<config_version>"`, a save
 * without `If-Match` is 428 `precondition_required`, with another version 412
 * `version_conflict`. Domains are normalized and checked like the API does
 * (`DomainInput`), on a short public suffix list instead of the whole PSL.
 */

type ProjectSettings = components["schemas"]["ProjectSettings"];

/** `mlk_project_domains=0|1|3`: the settings of a project that has not saved its own, by domain count (4-03). */
export const PROJECT_DOMAINS_COOKIE = "mlk_project_domains";

const domainsScenario = (): ProjectSettings | undefined => {
  const count = cookie(PROJECT_DOMAINS_COOKIE);
  return count === undefined ? undefined : settingsByDomainCount[count];
};

/** Multi-label public suffixes the mock knows; any single label is refused before this list. */
const PUBLIC_SUFFIXES: ReadonlySet<string> = new Set(["co.uk", "org.uk", "ac.uk", "com.au", "com.ua", "co.jp", "com.br", "github.io", "vercel.app", "pages.dev"]);
const LABEL = "[a-z0-9]([a-z0-9-]{0,61}[a-z0-9])?";
const HOSTNAME = new RegExp(`^${LABEL}(\\.${LABEL})+$`);
const SINGLE_LABEL = new RegExp(`^${LABEL}$`);

const PATCH = z.object({
  domains: z.array(z.string().min(1).max(253)).optional(),
  path_templates: z.array(z.string()).optional(),
  property_policy: z.enum(["open", "allowlist"]).optional(),
  property_denylist: z.array(z.string()).optional(),
  property_allowlist: z.array(z.string()).optional(),
  blocked_event_names: z.array(z.string()).optional(),
});

/** Lower case, no trailing dot and one leading `www.`, as the API stores a domain. */
const normalizeDomain = (domain: string): string => domain.toLowerCase().replace(/\.$/, "").replace(/^www\./, "");

function domainCode(domain: string): string | null {
  if (SINGLE_LABEL.test(domain)) return "domain_single_label";
  if (!HOSTNAME.test(domain)) return "invalid_format";
  return PUBLIC_SUFFIXES.has(domain) ? "domain_public_suffix" : null;
}

/** The API's 422 for the first domain it refuses, at `/domains/<i>`; null when all of them pass. */
export function domainsRefusal(domains: readonly string[]): Response | null {
  const normalized = domains.map(normalizeDomain);
  const refusedIndex = normalized.findIndex((domain) => domainCode(domain) !== null);
  if (refusedIndex < 0) return null;
  return fieldFailure([{ path: `/domains/${refusedIndex}`, code: domainCode(normalized[refusedIndex] ?? "") ?? "invalid_format" }]);
}

/** The settings of a project created with domains (`ProjectInput.domains`), stored as a save would store them. */
export const createdSettings = (domains: readonly string[]): ProjectSettings => ({ ...mockSettings, domains: [...new Set(domains.map(normalizeDomain))] });

export const settingsAnswer = (status: number, settings: ProjectSettings): Response => response(status, settings, { ETag: `"${settings.config_version}"` });

/** The project's current settings: saved ones, a domain-count scenario, or the fixture default. */
export const settingsOf = ({ state, project }: MockProjectRoute): ProjectSettings => state.settings[project.id] ?? domainsScenario() ?? mockSettings;

function save({ state, project }: MockProjectRoute, settings: ProjectSettings, ifMatch: string | null, body: unknown): Response {
  if (ifMatch === null) return failure(428, "precondition_required");
  if (ifMatch !== `"${settings.config_version}"`) return failure(412, "version_conflict");
  const parsed = PATCH.safeParse(body);
  if (!parsed.success) return schemaFailure(parsed.error);
  const refused = parsed.data.domains === undefined ? null : domainsRefusal(parsed.data.domains);
  if (refused !== null) return refused;
  const domains = parsed.data.domains?.map(normalizeDomain);
  // Only the fields the patch names change; zod leaves the others undefined.
  const changes = Object.fromEntries(Object.entries(parsed.data).filter(([, value]) => value !== undefined)) as Partial<ProjectSettings>;
  const updated: ProjectSettings = {
    ...settings, ...changes, ...(domains === undefined ? {} : { domains: [...new Set(domains)] }),
    config_version: settings.config_version + 1, updated_at: MOCK_NOW, updated_by: { kind: "user", user_id: state.session.user.id, user_deleted: false },
  };
  writeState({ ...state, settings: { ...state.settings, [project.id]: updated } });
  return settingsAnswer(200, updated);
}

export function handleSettings(request: Request, path: string, body: unknown): Response | undefined {
  if (!/^\/v1\/orgs\/[^/]+\/projects\/[^/]+\/settings$/.test(path) || !["GET", "PATCH"].includes(request.method)) return undefined;
  const route = resolveProject(path);
  if (route === null) return undefined;
  if (route instanceof Response) return route;
  const settings = settingsOf(route);
  if (request.method === "GET") return chosenErrorOf("getProjectSettings") ?? settingsAnswer(200, settings);
  return chosenErrorOf("updateProjectSettings") ?? save(route, settings, request.headers.get("If-Match"), body);
}
