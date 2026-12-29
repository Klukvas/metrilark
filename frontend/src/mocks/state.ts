import type { components } from "@/lib/api/schema.gen";
import { mockSession } from "@/mocks/data";
import { mockOrganizations, mockMembers, mockSessions, mockReadProjects } from "../../fixtures/dto/auth-management";
import { funnelList } from "../../fixtures/dto/funnels";
import { goalList } from "../../fixtures/dto/goals-list";
import { MOCK_ORG_ID } from "../../fixtures/dto/session";

type Schemas = components["schemas"];
export type Mail = { readonly recipient: string; readonly path: string; readonly token: string; readonly organizationId?: string; readonly invitationId?: string };
/** A checkout of the mock provider (4-05): `polls` counts `getCheckout` until the mock confirms it. */
export type MockCheckout = Schemas["Checkout"] & { readonly polls: number };
/** The first answer to a payment `Idempotency-Key`: a repeat with the same body gets it again. */
export type MockPayment = { readonly body: string; readonly status: number; readonly response: unknown };
/** One organization's billing (4-05); `seed` is the `getSubscription` case it started from. */
export type MockBilling = {
  readonly seed: string;
  readonly subscription: Schemas["Subscription"];
  readonly checkouts: readonly MockCheckout[];
  readonly payments: Readonly<Record<string, MockPayment>>;
  /** The subscription before the live checkout made it `pending`: a failed or expired checkout brings it back. */
  readonly former?: Schemas["Subscription"];
};
/** A diagnostic token the mock issued (4-03): enough for the rate limit and `active_checks`, never the value. */
export type MockDiagnosticToken = {
  readonly environment: Schemas["EnvironmentName"];
  readonly source_class: Schemas["DiagnosticTokenRequest"]["source_class"];
  readonly issued_at: number;
  readonly expires_at: number;
};
/** An export job (4-13): `polls` counts `getExport` until the mock finishes it. */
export type MockExportJob = Schemas["ExportJob"] & { readonly polls: number };
/** A property key deletion (4-13): `polls` counts `getPropertyDeletion`, one stage per poll. */
export type MockPropertyDeletion = Schemas["PropertyDeletion"] & { readonly polls: number };
const STATE_VERSION = 8;
export type MockState = {
  readonly version: typeof STATE_VERSION;
  readonly session: Schemas["CurrentSession"];
  readonly organizations: readonly Schemas["Organization"][];
  readonly projects: Readonly<Record<string, Schemas["ProjectList"]>>;
  readonly members: Readonly<Record<string, Schemas["MemberList"]>>;
  readonly invitations: Readonly<Record<string, Schemas["InvitationList"]>>;
  readonly keys: Readonly<Record<string, Schemas["BackendKeyList"]>>;
  /** Read tokens per organization id (ADR-0013); the secret is never kept. */
  readonly readTokens: Readonly<Record<string, readonly Schemas["ReadToken"][]>>;
  readonly environments: Readonly<Record<string, Schemas["EnvironmentList"]>>;
  readonly settings: Readonly<Record<string, Schemas["ProjectSettings"]>>;
  /** Goals and funnels per project id (4-02); a project without an entry has none. */
  readonly goals: Readonly<Record<string, Schemas["GoalList"]>>;
  readonly funnels: Readonly<Record<string, Schemas["FunnelList"]>>;
  /** Diagnostic tokens per project id, oldest first. */
  readonly diagnosticTokens: Readonly<Record<string, readonly MockDiagnosticToken[]>>;
  /** Billing per organization id; an organization without an entry starts from its seed. */
  readonly billing: Readonly<Record<string, MockBilling>>;
  /** Deletion resources by organization or project id while the entity is in `deleting.*` (4-05 S7). */
  readonly deletions: Readonly<Record<string, Schemas["Deletion"]>>;
  /** Export jobs per organization id, newest first; an organization without an entry starts from its seed. */
  readonly exports: Readonly<Record<string, readonly MockExportJob[]>>;
  /** Property key deletions per project id, newest first. */
  readonly propertyDeletions: Readonly<Record<string, readonly MockPropertyDeletion[]>>;
  /** Registry statuses changed by approve, deny and deletion, per project id and key. */
  readonly propertyStatuses: Readonly<Record<string, Readonly<Record<string, Schemas["PropertyKeyInfo"]["status"]>>>>;
  readonly sessions: Schemas["UserSessionList"];
  readonly mail: readonly Mail[];
  readonly consumedTokens: readonly string[];
  readonly attempts: Readonly<Record<string, number>>;
  readonly reauthenticated: boolean;
  readonly sequence: number;
};
/** The demo project — the first of the demo organization — has the fixture goals and funnels. */
const DEMO_PROJECT_ID = mockReadProjects[MOCK_ORG_ID]?.items[0]?.id ?? "";
const INITIAL: MockState = {
  version: STATE_VERSION, session: mockSession, organizations: mockOrganizations, projects: mockReadProjects,
  members: Object.fromEntries(mockOrganizations.map((organization) => [organization.id, { items: [...mockMembers] }])),
  invitations: {}, keys: {}, readTokens: {}, environments: {}, settings: {}, goals: { [DEMO_PROJECT_ID]: goalList }, funnels: { [DEMO_PROJECT_ID]: funnelList }, diagnosticTokens: {}, billing: {}, deletions: {}, exports: {}, propertyDeletions: {}, propertyStatuses: {}, sessions: mockSessions, mail: [], consumedTokens: [], attempts: {}, reauthenticated: false, sequence: 100,
};
const STORAGE_KEY = "mlk_mock_state";
let memory = INITIAL;

export function readState(): MockState {
  if (typeof sessionStorage === "undefined") return memory;
  const stored = sessionStorage.getItem(STORAGE_KEY);
  if (stored === null) return INITIAL;
  // This storage belongs exclusively to the mock build; versioning discards old
  // layouts after a developer rebuild without introducing production state.
  const parsed: unknown = JSON.parse(stored);
  if (typeof parsed !== "object" || parsed === null || !("version" in parsed) || parsed.version !== STATE_VERSION) return INITIAL;
  return parsed as MockState;
}
export function writeState(state: MockState): void {
  memory = state;
  if (typeof sessionStorage !== "undefined") {
    sessionStorage.setItem(STORAGE_KEY, JSON.stringify(state));
    sessionStorage.setItem("mlk_mock_mail", JSON.stringify(state.mail));
  }
}
export function cookie(name: string): string | undefined {
  if (typeof document === "undefined") return undefined;
  return document.cookie.split("; ").find((part) => part.startsWith(`${name}=`))?.slice(name.length + 1);
}
export function setSignedIn(signedIn: boolean): void {
  if (typeof document !== "undefined") document.cookie = `mlk_mock_session=${signedIn ? "active" : "none"}; path=/; SameSite=Lax`;
}
export function mockId(prefix: string, sequence: number): string {
  const alphabet = "0123456789abcdefghjkmnpqrstvwxyz";
  const encoded = sequence.toString(32).split("").map((digit) => alphabet[Number.parseInt(digit, 32)]).join("");
  return `${prefix}_${encoded.padStart(26, "0")}`;
}
export function response(status: number, body?: unknown, headers?: HeadersInit): Response {
  return new Response(status === 204 ? null : JSON.stringify(body), {
    status, headers: { "Content-Type": "application/json", "X-Mock-Source": "metrilark-mock-transport", ...headers },
  });
}
export function failure(status: number, code: string, details?: Schemas["ErrorDetails"]): Response {
  return response(status, { code, message: "Mock request could not be completed", ...(details ? { details } : {}) });
}
