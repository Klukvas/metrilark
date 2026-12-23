import { isHostname } from "@/lib/integration/contract-patterns";

/**
 * `https://<Hostname>[:port]` exactly as configured: lower-case host of two or
 * more labels, an optional port 1–65535 without a leading zero, and nothing
 * else (no path, query, fragment, user info or whitespace). Configured origins
 * of other hosts (ingest, payment providers) are checked against it before the
 * dashboard puts them into a link or compares a URL with them.
 */
const ORIGIN = /^https:\/\/([^:/]+)(?::([1-9][0-9]{0,4}))?$/;
const MAX_PORT = 65_535;

export function isHttpsOrigin(value: string): boolean {
  const match = ORIGIN.exec(value);
  const [, host = "", port] = match ?? [];
  return match !== null && isHostname(host) && (port === undefined || Number(port) <= MAX_PORT);
}
