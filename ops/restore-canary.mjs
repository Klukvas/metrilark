// ADR-0008 §15. One invocation sends one minute. Never reuse a client whose
// diagnostic token may have been disabled by the ingestion endpoint.
import { readFile } from "node:fs/promises";

export async function sendCanary({ endpoint, backendKey, diagnosticToken }, Client, now = Date.now()) {
  if (!backendKey || !diagnosticToken || !endpoint) throw new Error("canary_unconfigured");
  const minute = Math.floor(now / 60000);
  const event = {
    name: "restore_canary",
    event_id: `mlk_restore_${minute}`,
    occurred_at: new Date(minute * 60000).toISOString(),
  };
  const client = new Client({ endpoint, backendKey, diagnosticToken, retryBudgetMs: 10000 });
  const result = await client.send(event, { timeoutMs: 15000 });
  const [batch] = result.batches;
  const rows = batch?.response?.results;
  if (result.requeued || result.batches.length !== 1 || batch.discarded ||
      batch.httpStatus !== 202 || rows?.length !== 1 || rows[0].index !== 0 ||
      !["accepted", "duplicate"].includes(rows[0].status) ||
      (rows[0].event_id !== undefined && rows[0].event_id !== event.event_id)) {
    throw new Error("canary_not_accepted");
  }
  return { minute, status: rows[0].status };
}

if (import.meta.main) {
  try {
    const { Metrilark } = await import("../sdk/server-ts/dist/index.js");
    const secret = async (path) => (await readFile(path, "utf8")).trim();
    const result = await sendCanary({
      endpoint: process.env.METRILARK__RESTORE_CANARY__ENDPOINT,
      backendKey: await secret(process.env.METRILARK__RESTORE_CANARY__BACKEND_KEY_FILE),
      diagnosticToken: await secret(process.env.METRILARK__RESTORE_CANARY__DIAGNOSTIC_TOKEN_FILE),
    }, Metrilark);
    console.log(JSON.stringify(result));
  } catch {
    // File names, responses, keys and transport errors must stay out of logs.
    console.error("restore_canary_failed");
    process.exitCode = 1;
  }
}
