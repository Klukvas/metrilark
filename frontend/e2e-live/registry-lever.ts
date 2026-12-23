import { execFile } from "node:child_process";
import { resolve } from "node:path";
import { promisify } from "node:util";

const execute = promisify(execFile);
/** The pass reads the 7-day window from ClickHouse: seconds on the stand, well within this. */
const REGISTRY_RUN_TIMEOUT_MS = 200_000;

/** `live_stack.py <command>` against the stand of `scripts/ci.sh --only live-e2e`. */
/** live_stack.py's own one-line refusal: static codes and paths only, never a statement or a value. */
const REFUSAL_LINE = /^live_stack: [\w ./:,'-]{1,200}$/;

export async function lever(command: string, args: readonly string[], refusal: string, timeout = 60_000, showRefusal = false): Promise<void> {
  const state = process.env.METRILARK_LIVE_STATE_DIR;
  if (!state) throw new Error(`METRILARK_LIVE_STATE_DIR is not set: ${command} needs the stand of \`scripts/ci.sh --only live-e2e\``);
  try {
    await execute("python3", ["-I", resolve("../scripts/dev/live_stack.py"), command, "--state-dir", state, ...args], { timeout, maxBuffer: 64 * 1024 });
  } catch (error) {
    // psql's stderr may quote the statement or a value: only the registry pass, whose CLI prints static codes,
    // forwards live_stack.py's last line, and only when it has the expected shape.
    const stderr = showRefusal && typeof error === "object" && error && "stderr" in error ? String(error.stderr) : "";
    const reason = stderr.trim().split("\n").at(-1) ?? "";
    throw new Error(`live_stack.py ${command}: ${refusal}${REFUSAL_LINE.test(reason) ? ` (${reason})` : ""}`);
  }
}

/**
 * 4-13 B1: the worker's registry pass now (`metrilark registry run` with the
 * worker's own logins), so keys and event names sent by a test reach the
 * registry without waiting for the next UTC hour.
 */
export async function runRegistryPass(): Promise<void> {
  await lever("registry-run", [], "the registry pass failed or the stand runs no worker", REGISTRY_RUN_TIMEOUT_MS, true);
}

/**
 * 4-13 B2: an open `registry_hold` of kind `property_key` on one key of a
 * project, as a restore leaves it (a harness write; the stand has no
 * test-hooks), and its removal.
 */
export async function holdPropertyKey(projectId: string, key: string): Promise<void> {
  await lever("registry-hold", ["--project", projectId, "--key", key], `no new hold of the key in ${projectId}`);
}

export async function releasePropertyKey(projectId: string, key: string): Promise<void> {
  await lever("registry-release", ["--project", projectId, "--key", key], `no open hold of the key in ${projectId}`);
}

/**
 * 4-13 S9: an open `registry_hold` of a whole project or organization, as a
 * restore leaves it, and its removal: the hold screens on the real API.
 */
export async function holdProject(projectId: string): Promise<void> {
  await lever("registry-hold", ["--project", projectId], `no new hold of ${projectId}`);
}

export async function releaseProject(projectId: string): Promise<void> {
  await lever("registry-release", ["--project", projectId], `no open hold of ${projectId}`);
}

export async function holdOrganization(organizationId: string): Promise<void> {
  await lever("registry-hold", ["--organization", organizationId], `no new hold of ${organizationId}`);
}

export async function releaseOrganization(organizationId: string): Promise<void> {
  await lever("registry-release", ["--organization", organizationId], `no open hold of ${organizationId}`);
}
