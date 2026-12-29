/** What exists: projects, dimensions, goals and funnels. */
import * as z from "zod";
import { itemList, parseResponse, projectList } from "../api/responses.js";
import * as inputs from "../inputs.js";
import { defined, type Query } from "./report-request.js";
import { defineTool, type ToolDefinition } from "./tool.js";

const listProjects = defineTool({
  name: "list_projects",
  description: "Projects (sites) of the configured organization with their ids and timezones.",
  input: z.strictObject({}),
  async run(_input, { api }) {
    const body = await api.get("/v1/orgs/{org_id}/projects");
    const items = parseResponse(projectList, body).items.map((project) => ({
      id: project.id,
      name: project.name,
      timezone: project.timezone,
      primary_goal_id: project.primary_goal_id,
      lifecycle_state: project.lifecycle_state,
    }));
    return { summary: `${String(items.length)} projects.`, data: { items } };
  },
});

const listDimensions = defineTool({
  name: "list_dimensions",
  description: "Dimensions available for breakdowns and filters, including custom properties.",
  input: z.strictObject({ project_id: inputs.projectId, environment: inputs.environment }),
  async run({ project_id, environment }, { api }) {
    const body = await api.get(
      "/v1/orgs/{org_id}/projects/{project_id}/dimensions",
      { project_id },
      defined<Query<"listDimensions">>({ environment }),
    );
    const data = parseResponse(itemList, body);
    return { summary: `${String(data.items.length)} dimensions.`, data };
  },
});

const listGoals = defineTool({
  name: "list_goals",
  description: "Conversion goals of a project.",
  input: z.strictObject({ project_id: inputs.projectId }),
  async run({ project_id }, { api }) {
    const body = await api.get("/v1/orgs/{org_id}/projects/{project_id}/goals", { project_id });
    const data = parseResponse(itemList, body);
    return { summary: `${String(data.items.length)} goals.`, data };
  },
});

const listFunnels = defineTool({
  name: "list_funnels",
  description: "Saved funnels of a project.",
  input: z.strictObject({ project_id: inputs.projectId }),
  async run({ project_id }, { api }) {
    const body = await api.get("/v1/orgs/{org_id}/projects/{project_id}/funnels", { project_id });
    const data = parseResponse(itemList, body);
    return { summary: `${String(data.items.length)} funnels.`, data };
  },
});

export const catalogTools: readonly ToolDefinition[] = [
  listProjects,
  listDimensions,
  listGoals,
  listFunnels,
];
