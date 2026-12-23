import { execFile } from "node:child_process";
import { resolve } from "node:path";
import { promisify } from "node:util";

const execute = promisify(execFile);

/**
 * 4-05 B3: the organization's fresh trial ended `days` ago and it was never
 * paid — the state the subscription timer reaches after 30 days. The stand has
 * no test-hooks, so this is the harness write of 4-04 S15 (D-21):
 * `live_stack.py unpaid` in the stand's control-plane PostgreSQL. It refuses an
 * organization with a subscription or without a started trial.
 */
export async function endTrialUnpaid(organizationId: string, days: number): Promise<void> {
  const state = process.env.METRILARK_LIVE_STATE_DIR;
  if (!state) throw new Error("METRILARK_LIVE_STATE_DIR is not set: the unpaid lever needs the stand of `scripts/ci.sh --only live-e2e`");
  try {
    await execute("python3", ["-I", resolve("../scripts/dev/live_stack.py"), "unpaid", "--state-dir", state,
      "--organization", organizationId, "--days", String(days)], { timeout: 60_000, maxBuffer: 64 * 1024 });
  } catch {
    // psql's stderr may quote the statement; never forward it into the report.
    throw new Error(`live_stack.py unpaid refused ${organizationId}: not a fresh trial without a subscription, or the stand's PostgreSQL is unreachable`);
  }
}
