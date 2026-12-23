import type { components } from "@/lib/api/schema.gen";
import ids from "@fixtures/vectors/ids.json";
import { mockSession, mockProjectsByOrg } from "./session";

type Schemas = components["schemas"];
export const MOCK_NOW = "2026-11-14T10:00:00Z";

// These operations have no shared JSON fixture yet. Read identities and project
// envelopes come from the sanitized Rust responses in session.ts.
export const mockOrganizations: readonly Schemas["Organization"][] = mockSession.organizations.map((organization) => ({
  id: organization.id, name: organization.name, lifecycle_state: organization.lifecycle_state,
  created_at: MOCK_NOW, deletion: organization.deletion, registry_hold: organization.registry_hold,
}));
export const mockMembers: readonly Schemas["Member"][] = [{
  user_id: mockSession.user.id, email: mockSession.user.email, name: mockSession.user.name ?? null,
  user_deleted: false, role: "owner", joined_at: MOCK_NOW,
}];
export const mockSessions = { items: [{
  id: mockSession.session.id, device_label: "Chromium · Linux", created_at: MOCK_NOW,
  last_active_on: "2026-11-14", current: true,
}, {
  id: "ses_01j3tw4000e00800000000002b", device_label: "Firefox · macOS", created_at: MOCK_NOW,
  last_active_on: "2026-11-13", current: false,
}] } satisfies Schemas["UserSessionList"];
/**
 * Valid public ids of the shared vectors (4-03 S7): the connection screen builds
 * its snippet only from an id in the API's format, so a placeholder id would
 * leave the mock build without an instruction.
 */
function publicIdVector(id: string): string {
  const found = ids.public_ids.find((item) => item.id === id && item.valid);
  if (found?.normalized === undefined) throw new Error(`The shared identifier vector ${id} is missing`);
  return found.normalized;
}
export const mockEnvironments = { items: [
  { name: "production", public_id: publicIdVector("pk-prod-zero"), hostname_filter_enabled: false },
  { name: "staging", public_id: publicIdVector("pk-stg-seq"), hostname_filter_enabled: false },
] } satisfies Schemas["EnvironmentList"];
export const mockSettings = {
  config_version: 1, domains: [], path_templates: [], property_policy: "open", property_denylist: [], property_allowlist: [], blocked_event_names: [], updated_at: MOCK_NOW,
} satisfies Schemas["ProjectSettings"];
export const mockReadProjects = mockProjectsByOrg;
