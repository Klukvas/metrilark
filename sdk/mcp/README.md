# Metrilark MCP server

A local [Model Context Protocol](https://modelcontextprotocol.io) server (stdio) that lets an assistant such as Claude Code or Claude Desktop answer "what is going on on my site" from your Metrilark reports. It calls the REST API with a read token ([ADR-0013](../../docs/adr/0013-read-api-tokens.md)) and can only read. It is run from a checkout and is not published to npm.

## Build

Node.js 24 and the pinned pnpm (`corepack enable`):

```bash
cd sdk/mcp
pnpm install --frozen-lockfile
pnpm build
```

The server is `sdk/mcp/dist/index.js`. Rebuild after pulling changes.

## Read token

A token belongs to one user in one organization, has the viewer role, always expires (90 days unless you choose otherwise, at most 365) and is shown once. Choose a short lifetime.

A panel screen (account → read tokens) is the intended way to create and revoke tokens. It comes in a later release; use it when available.

### Interim: create a token from the browser console

Only until the panel screen exists. Sign in to the panel, open the developer console on that page, set your organization id and run:

```js
const session = await (await fetch("/api/session")).json();
console.log(session.organizations); // the organization id is org_…
const org = "org_REPLACE_ME";
const send = async (method, url, body) => {
  const response = await fetch(url, {
    method,
    headers: { "content-type": "application/json", "x-csrf-token": session.csrf_token },
    body: body && JSON.stringify(body),
  });
  const reply = response.status === 204 ? {} : await response.json();
  if (response.ok) return reply;
  if (reply.code === "invalid_credentials") throw new Error("Wrong password.");
  throw new Error(`${url}: HTTP ${response.status} ${reply.code}`);
};
// Creating a token needs a fresh password confirmation. The dialog does not mask the input.
await send("POST", "/api/auth/reauth", { password: prompt("Password") });
const created = await send("POST", `/api/v1/orgs/${org}/read-tokens`, {
  name: "mcp",
  expires_at: new Date(Date.now() + 30 * 86_400_000).toISOString(),
});
console.log("token id (needed to revoke):", created.token.id);
console.log("secret (shown once):", created.secret);
```

To revoke it, run the first block up to the end of `send` again and then:

```js
await send("DELETE", `/api/v1/orgs/${org}/read-tokens/TOKEN_ID`);
```

A lost token id is listed by `GET /api/v1/orgs/{org_id}/read-tokens`. A password change or an access recovery revokes all of your tokens.

## Configuration

Environment variables only; the server refuses to start if one is missing or malformed.

| Variable               | Value                                                                                                           |
| ---------------------- | --------------------------------------------------------------------------------------------------------------- |
| `METRILARK_API_URL`    | Origin of the panel, for example `https://app.example.invalid`. `http://` only for `localhost` and `127.0.0.1`. |
| `METRILARK_READ_TOKEN` | The read token, `mlk_rt_…`.                                                                                     |
| `METRILARK_ORG`        | Organization id, `org_…`. The assistant cannot choose another one.                                              |

### Claude Code

```bash
claude mcp add --env METRILARK_API_URL=https://app.example.invalid \
  --env METRILARK_READ_TOKEN=mlk_rt_REPLACE_ME \
  --env METRILARK_ORG=org_REPLACE_ME \
  --transport stdio --scope user metrilark \
  -- node /absolute/path/to/metrilark/sdk/mcp/dist/index.js
```

Keep `--transport` between the last `--env` and the name, otherwise the name is read as one more variable. The command above also lands in your shell history; delete that entry, or write the server into the configuration with an editor instead. Do not use `--scope project`: it writes the values into `.mcp.json`, which is meant for version control.

### Claude Desktop

Add to `claude_desktop_config.json` (Settings → Developer → Edit Config) and restart the application. If it cannot find `node`, give the absolute path from `which node`.

```json
{
  "mcpServers": {
    "metrilark": {
      "command": "node",
      "args": ["/absolute/path/to/metrilark/sdk/mcp/dist/index.js"],
      "env": {
        "METRILARK_API_URL": "https://app.example.invalid",
        "METRILARK_READ_TOKEN": "mlk_rt_REPLACE_ME",
        "METRILARK_ORG": "org_REPLACE_ME"
      }
    }
  }
}
```

## Tools

All read-only. Periods default to the last 30 days (at most 366), rows to 20 (at most 100), the environment to `production`.

| Tool                | Answers                                                    | API operation         |
| ------------------- | ---------------------------------------------------------- | --------------------- |
| `list_projects`     | Which sites exist                                          | `listProjects`        |
| `list_dimensions`   | What can be broken down and filtered                       | `listDimensions`      |
| `list_goals`        | Goals                                                      | `listGoals`           |
| `list_funnels`      | Funnels                                                    | `listFunnels`         |
| `get_overview`      | How a site is doing, against the previous period           | `getOverviewReport`   |
| `get_timeseries`    | One metric over time                                       | `getTimeseriesReport` |
| `get_breakdown`     | Pages (with `time_on_page`), sources, UTM, devices, events | `getBreakdownReport`  |
| `get_goals_report`  | Conversions                                                | `getGoalsReport`      |
| `get_funnel_report` | Funnel steps                                               | `getFunnelReport`     |
| `get_realtime`      | The last 30 minutes                                        | `getRealtimeReport`   |
| `get_portfolio`     | All sites at once                                          | `getPortfolioReport`  |

The server sends one request at a time and shares the report limits with your panel session. One HTTP attempt may take 25 seconds; a whole tool call, with its time in the queue, one `Retry-After` wait of up to 30 seconds and every attempt, ends after 50 seconds at the latest. Cancelling the call in the client aborts its requests.

## Security

- The token stays in the environment of the server process. It is not written to logs, tool results or errors. The configuration files above hold it in plain text: keep them out of git and readable by you only.
- Give the token a short lifetime and revoke it when you stop using the server.
- Page paths, referrers, UTM values and event names are written by anonymous visitors of your sites, and the assistant reads them. The server marks them as untrusted data and offers no tool that changes anything, but the assistant may have other tools: review what it does after reading analytics.
- Report data goes to the assistant, and therefore to its model provider.
- No access to members, invitations, audit, billing, usage, keys, the profile, exports, diagnostics or raw events.

## Development

```bash
pnpm lint
pnpm typecheck
pnpm test   # builds, then runs against a mock API on the loopback
```

`pnpm gen:api` writes `src/api/schema.gen.ts` from [the OpenAPI contract](../../docs/contracts/api.openapi.yaml); the other scripts run it for you.
