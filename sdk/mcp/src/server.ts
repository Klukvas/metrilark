import { McpServer } from "@modelcontextprotocol/server";
import { createClient, type ApiClient, type ClientOptions } from "./api/client.js";
import { parseResponse, projectList } from "./api/responses.js";
import type { Config } from "./config.js";
import { todayIn } from "./period.js";
import { activityTools } from "./tools/activity.js";
import { catalogTools } from "./tools/catalog.js";
import { conversionTools } from "./tools/conversions.js";
import { trafficTools } from "./tools/traffic.js";
import { UNTRUSTED_NOTICE, type ToolContext, type ToolDefinition } from "./tools/tool.js";

export const tools: readonly ToolDefinition[] = [
  ...catalogTools,
  ...trafficTools,
  ...conversionTools,
  ...activityTools,
];

export interface ServerOptions extends ClientOptions {
  readonly now?: () => Date;
}

function createToday(api: ApiClient, now: () => Date): ToolContext["today"] {
  return async (projectId) => {
    const body = await api.get("/v1/orgs/{org_id}/projects");
    const projects = parseResponse(projectList, body).items;
    const wanted = projects.filter(
      (project) => projectId === undefined || project.id === projectId,
    );
    // An unknown project is left for the report itself to refuse.
    const days = wanted.map((project) => todayIn(project.timezone, now())).sort();
    return days.at(-1) ?? todayIn("UTC", now());
  };
}

export function redactor(config: Config): (text: string) => string {
  return (text) => text.replaceAll(config.token, "[redacted]");
}

/** Returns a factory: the stdio entry builds one server per connection. */
export function serverFactory(config: Config, options: ServerOptions = {}): () => McpServer {
  const api = createClient(config, options);
  const now = options.now ?? (() => new Date());
  const contextFor = (cancelled: AbortSignal): ToolContext => {
    const client = api.forCall(cancelled);
    return { api: client, now, today: createToday(client, now) };
  };
  return () => {
    const server = new McpServer(
      { name: "metrilark", version: "0.1.0" },
      { instructions: `Read-only web analytics reports from Metrilark. ${UNTRUSTED_NOTICE}` },
    );
    for (const tool of tools) tool.register(server, contextFor, redactor(config));
    return server;
  };
}
