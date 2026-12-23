import { isHttpsOrigin } from "@/lib/url/https-origin";
import { z } from "@/lib/validation";

/**
 * The origin of the ingest host for the connection snippets (4-03 R5, ADR-0010
 * п. 3). The dashboard cannot derive it from its own `location`: the app and
 * ingest hosts are configured independently, and a guess would hand customers
 * a wrong snippet. So the web process reads `METRILARK_INGEST_ORIGIN` on the
 * server and refuses to render the instruction without it; only the mock
 * build falls back to the local ingest host.
 */

declare const ingestOriginBrand: unique symbol;
/** `https://<Hostname>[:port]`, checked; safe inside an HTML attribute or a string literal. */
export type IngestOrigin = string & { readonly [ingestOriginBrand]: true };

export const MOCK_INGEST_ORIGIN = "https://ingest.metrilark.localhost" as IngestOrigin;

const VARIABLE = "METRILARK_INGEST_ORIGIN";

const ingestOriginSchema = z.string().refine(isHttpsOrigin, { message: "expected https://<lower-case host>[:port] without a path" });

export function ingestOriginFrom(env: Readonly<Record<string, string | undefined>>): IngestOrigin {
  const value = env[VARIABLE];
  if (value === undefined || value === "") {
    if (env.METRILARK_MOCK_API === "1") return MOCK_INGEST_ORIGIN;
    throw new Error(`${VARIABLE} is not set: the connection instruction needs the ingest origin`);
  }
  const parsed = ingestOriginSchema.safeParse(value);
  if (!parsed.success) throw new Error(`${VARIABLE} is invalid: ${parsed.error.issues.map((issue) => issue.message).join("; ")}`);
  return parsed.data as IngestOrigin;
}

/**
 * The origin for the connection screen, or null when the variable is missing
 * or invalid (4-03 S7). The screen then says the instruction is unavailable
 * instead of failing the page: the status and the browser check do not need
 * the ingest host. The reason goes to the server log, not to the user.
 */
export function configuredIngestOrigin(env: Readonly<Record<string, string | undefined>>, report: (message: string) => void = console.error): IngestOrigin | null {
  try {
    return ingestOriginFrom(env);
  } catch (error) {
    report(`connection instruction disabled: ${error instanceof Error ? error.message : String(error)}`);
    return null;
  }
}
