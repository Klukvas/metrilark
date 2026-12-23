# Metrilark server TypeScript SDK

Node.js 24 ESM SDK for `POST /v1/events` with a backend key ([2-05](../../docs/backlog/stage-2.md#2-05-серверный-typescript-sdk)). Version 0.1.0, no runtime dependencies, not published yet.

```ts
import { Metrilark } from "@metrilark/server";

const backendKey = process.env.METRILARK_BACKEND_KEY;
if (!backendKey) throw new Error("Configure METRILARK_BACKEND_KEY");
const client = new Metrilark({
  backendKey,
  endpoint: "https://ingest.example.com/v1/events",
  onNotice: (notice) => applicationLogger.warn(notice),
});
await client.send({ name: "purchase", business_key: "order-1001", properties: { plan: "pro" } });
```

## Queue and delivery

- `send()` on a key stopped by 410 reports the events it discarded.
- `track(event)` validates one event and returns its `event_id` (UUIDv7 from CSPRNG bytes and the creation clock), including when capacity or a stopped key discards it. A returned id does not confirm delivery; watch `onNotice` for discards.
- `send(event | events)` validates the whole input first, so an invalid array leaves the queue untouched, then admits events in input order and flushes. Overflow discards appear as an extra `{ discarded: count }` batch outcome. `send([])` still flushes the existing queue.
- `flush()` sends the queue; flushes run in order.
- `maxQueueEvents` (default **1,000**) and `maxQueueBytes` (default **5 MiB**, 5,242,880 bytes) cap retained events per client. Both must be positive safe integers; both limits apply. Bytes are the sum of each privacy-cleaned event's compact JSON in UTF-8, including generated identity fields, without the request envelope or commas. These limits bound retained event data, rather than total process heap usage.
- Admission follows validation of the whole `send()` array. A large call temporarily prepares the entire input before applying capacity limits; these limits do not bound that call's temporary validation memory. Split large application inputs into smaller calls when that matters.
- The limits cover queued events and events captured by scheduled or running flushes, including retry waits. A captured flush reserves all its events until it finishes, even when earlier batches have completed. Completion or discard releases its reservation; events requeued after interruption keep theirs. `pending` counts only events currently in the queue, so it can be zero while capacity is full.
- New events that do not fit are discarded; existing events are kept. Each admission reports the overflow count through `onNotice({ type: "discard", count, reason: "queue_full" })`, without ids, payload or credentials. Later input events that fit can still be admitted.
- When every event in a `send()` overflows and no events are queued, it resolves the discard report immediately, without scheduling a flush or interrupting earlier delivery, regardless of `timeoutMs` or `signal`. If events are already queued (by `track()` or after an interrupted flush), it flushes them as an ordinary `send()` would. `send([])` still flushes the existing queue.
- There is no background timer and no persistent outbox. Events still pending when the process exits are lost.
- `flush({ timeoutMs, signal })` and `send(events, { timeoutMs, signal })` bound the wait. At the deadline or on abort the request in flight is aborted and a retry wait ends; undelivered events go back to the front of the queue with their ids, the report has `requeued`, and a `flush_incomplete` notice gives the count without payload. Flushes run in order, so a bounded flush also ends the flushes started before it: a shutdown flush is never stuck behind a long retry wait.
- Retry waits do not keep the process alive. Bound shutdown yourself:

```ts
process.once("SIGTERM", async () => {
  server.close();
  const report = await client.flush({ timeoutMs: 5_000 });
  if (report.requeued) applicationLogger.warn({ lostOnExit: report.requeued });
  process.exit(0);
});
```

`event_id`, `occurred_at` and the cleaned event stay byte-identical across retries, so a repeated request gets `duplicate`.

## `business_key`

A stable key for retries of the same business operation across process restarts; unique per environment and event name for seven days. Format: 1–128 printable ASCII bytes, no spaces or `@`, no JWT-like substring or E.164 phone number.

It must not contain personal data (email, phone number, name) or payment details. Use an order or payment ID. `business_key` не должен содержать персональные данные (email, телефон, имя) и платёжные реквизиты; используйте id заказа или платежа.

## Requests

- `Authorization: Bearer <backend key>`, `Content-Type: application/json`, query `sdk=node/<version>` on every request.
- The endpoint must be HTTPS; plain HTTP only for `localhost`, `127.0.0.1` and `[::1]`. Userinfo, query, fragment and any path other than `/v1/events` are rejected. Redirects are never followed.
- Batches hold at most 100 events and 524,288 bytes of compact JSON; one event at most 16,384 bytes. URL and referrer at most 2,048 bytes; properties at most 30 keys, 4,096 bytes, 256 bytes per string.
- Raw `url` and `referrer` may be longer than 2,048 bytes: the limit binds the cleaned event on the wire. The whole raw event must still fit 16,384 bytes, and a `url` that is not a URL or path (for example `mailto:`) makes `track()`/`send()` throw a generic "Invalid event" error.
- Privacy stage one runs before queuing ([privacy.md](../../docs/contracts/privacy.md)): URL and referrer cleaning, the SDK transport string of 2-20, removal of forbidden query parameters and PII keys. When a cleaned URL is still too long, query parameters are dropped in the contract order and, if needed, the URL itself; the event is kept and a `url_truncation` notice says how many were dropped.
- Integer properties with nine or more digits raise a `numeric_identifier_warning` notice without the value.
- A request is bounded by 30 seconds (`requestTimeoutMs` lowers it). The TCP connect to one address is bounded by 1 second; on a connection failure the SDK tries the next resolved A record (ADR-0001 §11). TLS and the response share the request bound. The URL hostname stays in `Host`, SNI and certificate validation.

## Responses and retries

Retries follow [ADR-0002 §11](../../docs/adr/0002-event-time-and-dedup.md#11-повторы-sdk): one rule for both SDKs (owner decision 2026-12-02).

| Response                                                  | SDK action                                                                         |
| --------------------------------------------------------- | ---------------------------------------------------------------------------------- |
| 202 `accepted` / `duplicate`                              | Success; the report has the validated per-event results                            |
| 202 per-event `conflict` / `rejected`                     | Discard that event, `discard` notice, no retry                                     |
| 202 whose ACK fails validation                            | Confirms nothing; retried                                                          |
| 400, 401, 403, 409, 413, 415 and other non-retried status | Discard, `discard` notice                                                          |
| 500 and any other 5xx except 502, 503, 504                | Server error, not a transient refusal: discard, `discard` notice, no retry         |
| 408, 499, 502, 503, 504, network error                    | Retry the unchanged surviving events; Caddy's own 502/503/504 by backoff alone     |
| 429 `quota_exceeded`                                      | `quota_exceeded` notice, wait at least 300 s, same budget                          |
| 429 with any other code, no code or a foreign body        | Retry like `rate_limited`                                                          |
| 410 `project_unavailable`                                 | Discard, notice, stop this key in this process — new clients with the same key too |

- Wait is `max(Retry-After, backoff)`. Backoff starts at one second with full jitter and a five-minute cap.
- `Retry-After` is read whatever its header case and counts only as whole seconds 1–300; it is kept when the body of the answer breaks. An HTTP date or other value counts as no header. Both SDKs run the shared vectors in `docs/contracts/fixtures/vectors/retry_after.json`. A value above 300 waits 300 s and raises a `retry_after_out_of_contract` notice.
- The retry budget is 24 hours from each event's creation (`retryBudgetMs`, up to 72 hours), measured as the larger of wall-clock and monotonic elapsed time. If a wait would outlast an event's budget, only that event is discarded; newer neighbours continue.

## Diagnostics

`diagnosticToken` adds `X-Metrilark-Diagnostic` and sends each event alone, never in a batch. The SDK checks the token syntax and normalizes its ASCII case; ingestion checks the rest. A 400 `diagnostic_token_invalid` discards that request, turns the token off for later requests (they go out as ordinary events) and raises a `diagnostic_token_disabled` notice.

## Secrets

Backend keys and diagnostic tokens never appear in reports, notices, thrown errors, `toString`, `JSON.stringify` or `util.inspect`. A response that echoes one is treated as if it had no body. The SDK has no logger and writes nothing to the console. Notice callbacks never delay delivery; their throws and rejections are swallowed without reading message, stack or cause.

Injected `transport`, `resolver`, `clock`, `random` and `randomBytes` are trusted application code: a transport necessarily receives the key and the payload. Do not log its arguments.

`fingerprintObject`, `fingerprintTag`, `fp_tag`, `businessKeyTag` and `jcs` are interop helpers checked against the shared vectors. Production fingerprint keys belong to ingestion only.

## Development

From this directory:

```sh
pnpm install --frozen-lockfile
pnpm lint        # ESLint (strict type-checked) and Prettier
pnpm typecheck   # tsc over src and tests
pnpm test        # unit, contract fixtures, loopback HTTP and HTTPS
pnpm build       # dist/ with type declarations
pnpm audit
```

Tests need Python 3, `openssl` and the repository fixtures in `docs/contracts/fixtures/`: one test compares percent decoding with the Python reference, the HTTPS test makes a throwaway localhost certificate. They do not contact ingestion.

Real-ingestion contract tests in `test/http.test.ts` run only when `METRILARK_INGEST_URL` (full `/v1/events` URL) and `METRILARK_INGEST_KEY` of an isolated test project are set; `METRILARK_INGEST_DIAGNOSTIC_TOKEN` adds the diagnostic check. They cover accepted, duplicate with an identical body, terminal 409, ordered batch results and terminal 401. Against the assembled stack they run after 2-32.

pnpm enforces the seven-day minimum release age of [ADR-0009](../../docs/adr/0009-tech-stack-hosting.md) and denies dependency build scripts, as in `frontend/`.

Version policy follows [contracts](../../docs/contracts/README.md#версионирование). The version comes from `package.json` and is not part of event payloads or fingerprints.
