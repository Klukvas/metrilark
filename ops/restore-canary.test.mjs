import assert from "node:assert/strict";
import test from "node:test";
import { sendCanary } from "./restore-canary.mjs";

const settings = { endpoint: "https://example.test/v1/events", backendKey: "test", diagnosticToken: "test" };

function fixture(status, seen, extra = {}) {
  return class {
    constructor(opts) {
      assert.equal(opts.diagnosticToken, settings.diagnosticToken);
    }
    async send(event) {
      seen.push(event);
      return { batches: [{
        httpStatus: 202, discarded: 0,
        response: { results: [{ index: 0, status, event_id: event.event_id }] },
        ...extra,
      }] };
    }
  };
}

test("retries have the same id and timestamp until the UTC minute rolls over", async () => {
  const events = [];
  const start = Date.UTC(2031, 2, 4, 12);
  await sendCanary(settings, fixture("accepted", events), start);
  await sendCanary(settings, fixture("duplicate", events), start + 59999);
  await sendCanary(settings, fixture("accepted", events), start + 60000);
  assert.deepEqual(events[0], events[1]);
  assert.deepEqual(events[0], {
    event_id: `mlk_restore_${start / 60000}`, name: "restore_canary", occurred_at: "2031-03-04T12:00:00.000Z",
  });
  assert.notEqual(events[0].event_id, events[2].event_id);
});

test("absence of the diagnostic token never sends an ordinary event", async () => {
  const seen = [];
  await assert.rejects(sendCanary({ ...settings, diagnosticToken: "" }, fixture("accepted", seen)), /unconfigured/);
  assert.equal(seen.length, 0);
});

test("HTTP success without an accepted row does not count", async () => {
  for (const result of [fixture("rejected", []), fixture("conflict", []), fixture("accepted", [], {discarded: 1}),
    fixture("accepted", [], {response: {results: []}}), fixture("accepted", [], {httpStatus: 400})]) {
    await assert.rejects(sendCanary(settings, result), /not_accepted/);
  }
});
