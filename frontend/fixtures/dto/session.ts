import type { components } from "@/lib/api/schema.gen";
import sessionInput from "@fixtures/dto/session.json";
import projectsInput from "@fixtures/dto/projects.json";

type Schemas = components["schemas"];

/** Real API read DTOs, sanitized to the shared demo identities. */
const sessionCase = sessionInput.cases.find((item) => item.operation === "getSession");
if (!sessionCase) throw new Error("The shared session fixture is missing");
export const mockSession = sessionCase.response as Schemas["CurrentSession"];
const [organization, secondOrganization] = mockSession.organizations;
if (!organization || !secondOrganization) throw new Error("The shared organization fixtures are missing");
export const MOCK_ORG_ID = organization.id;
export const MOCK_SECOND_ORG_ID = secondOrganization.id;
export const MOCK_CSRF_TOKEN = mockSession.csrf_token;

export const mockProjectsByOrg: Readonly<Record<string, Schemas["ProjectList"]>> = Object.fromEntries(
  projectsInput.cases
    .filter((item) => item.operation === "listProjects")
    .map((item) => [item.context.organization_id, item.response as Schemas["ProjectList"]]),
);
