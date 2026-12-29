import * as z from "zod";

export interface Config {
  /** Origin of the panel; the REST API lives under `/api` on it. */
  readonly apiOrigin: string;
  readonly token: string;
  readonly organizationId: string;
}

const LOOPBACK_HOSTS = new Set(["localhost", "127.0.0.1"]);

function isAllowedApiUrl(value: string): boolean {
  const url = URL.parse(value);
  if (url === null) return false;
  const secure =
    url.protocol === "https:" || (url.protocol === "http:" && LOOPBACK_HOSTS.has(url.hostname));
  const bare = url.username === "" && url.password === "" && url.search === "" && url.hash === "";
  return secure && bare && ["/", "/api", "/api/"].includes(url.pathname);
}

const environment = z.object({
  METRILARK_API_URL: z
    .string({ error: "is required" })
    .refine(
      isAllowedApiUrl,
      "must be the https:// origin of the panel (http:// only for localhost or 127.0.0.1)",
    ),
  METRILARK_READ_TOKEN: z
    .string({ error: "is required" })
    .regex(/^mlk_rt_[0-9A-Za-z]+$/, "must be a read token starting with mlk_rt_"),
  METRILARK_ORG: z
    .string({ error: "is required" })
    .regex(/^org_[0-9a-z]{26}$/, "must be an organization id (org_…)"),
});

/** Messages name the variable and the rule, never the value. */
export function loadConfig(env: Readonly<Record<string, string | undefined>>): Config {
  const parsed = environment.safeParse(env);
  if (!parsed.success) {
    const problems = parsed.error.issues.map((issue) => `${issue.path.join(".")} ${issue.message}`);
    throw new Error(`Invalid configuration: ${problems.join("; ")}`);
  }
  return {
    apiOrigin: new URL(parsed.data.METRILARK_API_URL).origin,
    token: parsed.data.METRILARK_READ_TOKEN,
    organizationId: parsed.data.METRILARK_ORG,
  };
}
