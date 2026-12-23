import { expect, test, type APIRequestContext } from "@playwright/test";
import { mailpitMail } from "./mailpit";

type Letter = { readonly ID: string; readonly To: readonly { readonly Address: string }[]; readonly Text: string; readonly HTML: string };
type Page = { readonly total: number; readonly messages: readonly Letter[] };
type FakeOptions = { readonly sequential?: boolean; readonly failures?: readonly { readonly call: number; readonly kind: "reject" | "non2xx" }[] };
const recipient = "owned@example.test";
const letter = (ID: string, path = "/invite", to = recipient): Letter => ({ ID, To: [{ Address: to }], Text: `https://old.local${path}#t=${ID}`, HTML: "" });

function mailbox(pages: readonly Page[], options: FakeOptions = {}) {
  const calls: URL[] = [];
  const reads: string[] = [];
  const letters = new Map(pages.flatMap(({ messages }) => messages.map((message) => [message.ID, message] as const)));
  const request = { get: (value: string, readOptions: { timeout: number }) => {
    const url = new URL(value);
    calls.push(url);
    expect(readOptions.timeout).toBeGreaterThan(0);
    const id = decodeURIComponent(url.pathname.split("/").at(-1) ?? "");
    const start = Number(url.searchParams.get("start"));
    if (url.pathname.endsWith("/messages")) expect(url.searchParams.get("limit")).toBe("100");
    else reads.push(id);
    const failure = options.failures?.find((entry) => entry.call === calls.length);
    if (failure?.kind === "reject") return Promise.reject(new Error("native-private-url?token=secret headers body"));
    const indexReads = calls.filter((call) => call.pathname.endsWith("/messages")).length;
    const page = options.sequential ? pages[Math.min(indexReads - 1, pages.length - 1)] : pages[start / 100];
    return Promise.resolve({ ok: () => failure?.kind !== "non2xx", json: () => Promise.resolve(url.pathname.endsWith("/messages") ? page : letters.get(id)) });
  } } as unknown as APIRequestContext;
  return { request, calls, reads };
}

test("stage1-gate: offline Mailpit scans second page and skips newer recipient mail of another kind", async () => {
  const first = [letter("newer", "/recover"), ...Array.from({ length: 99 }, (_, index) => letter(`foreign-${index}`, "/invite", "other@example.test"))];
  const fake = mailbox([{ total: 101, messages: first }, { total: 101, messages: [letter("target")] }]);
  expect(await mailpitMail(fake.request, "https://app.local")("OWNED@example.test", "/invite"))
    .toBe("https://app.local/invite#t=target");
  expect(fake.calls.filter((url) => url.pathname.endsWith("/messages")).map((url) => url.searchParams.get("start"))).toEqual(["0", "100"]);
  expect(fake.reads).toEqual(["newer", "target"]);
});

test("stage1-gate: offline Mailpit preserves first matching single-page selection", async () => {
  const fake = mailbox([{ total: 2, messages: [letter("first"), letter("second")] }]);
  expect(await mailpitMail(fake.request, "https://app.local")("owned@example.test", "/invite")).toBe("https://app.local/invite#t=first");
  expect(fake.reads).toEqual(["first"]);
});

test("stage1-gate: offline Mailpit deduplicates shifted pages and fails incomplete advertised inventory", async () => {
  const first = Array.from({ length: 100 }, (_, index) => letter(`id-${index}`));
  const fake = mailbox([{ total: 101, messages: first }, { total: 101, messages: [first[0] ?? letter("unused")] }]);
  await expect(mailpitMail(fake.request, "https://app.local", { maxPages: 5 })("owned@example.test", "/invite")).rejects.toThrow("page budget exhausted");
  expect(fake.reads).toEqual([]);
  expect(fake.calls.map((url) => url.searchParams.get("start"))).toEqual(["0", "100", "0", "100", "0"]);
});

test("stage1-gate: offline Mailpit page budget and stalled index fail explicitly", async () => {
  const fake = mailbox([{ total: 1000, messages: [letter("first")] }]);
  await expect(mailpitMail(fake.request, "https://app.local", { maxPages: 1 })(recipient, "/invite")).rejects.toThrow("page budget exhausted");
  const stalled = { get: () => new Promise(() => {}) } as unknown as APIRequestContext;
  await expect(mailpitMail(stalled, "https://app.local", { timeoutMs: 10 })(recipient, "/invite")).rejects.toThrow("phase=deadline");
});

test("stage1-gate: offline Mailpit restarts total shifts and discards incomplete passes", async () => {
  const first = Array.from({ length: 100 }, (_, index) => letter(`foreign-${index}`, "/invite", "other@example.test"));
  for (const interrupted of [{ total: 102, messages: [letter("discarded")] }, { total: 101, messages: [first[0] ?? letter("unused")] }, { total: 101, messages: [] }]) {
    const tail = interrupted.total === 102 ? [letter("target"), letter("foreign", "/invite", "other@example.test")] : [letter("target")];
    const fake = mailbox([{ total: 101, messages: first }, interrupted,
      { total: interrupted.total, messages: first }, { total: interrupted.total, messages: tail }], { sequential: true });
    expect(await mailpitMail(fake.request, "https://app.local")(recipient, "/invite")).toBe("https://app.local/invite#t=target");
    expect(fake.calls.filter((url) => url.pathname.endsWith("/messages")).map((url) => url.searchParams.get("start")))
      .toEqual(["0", "100", "0", "100"]);
    expect(fake.reads).toEqual(["target"]);
  }
});

test("stage1-gate: offline Mailpit retains one page budget across total shifts and polls", async () => {
  const first = Array.from({ length: 100 }, (_, index) => letter(`id-${index}`));
  const shifted = mailbox([{ total: 101, messages: first }, { total: 102, messages: [letter("shift")] },
    { total: 101, messages: first }, { total: 102, messages: [letter("shift")] }, { total: 101, messages: first }], { sequential: true });
  await expect(mailpitMail(shifted.request, "https://app.local", { maxPages: 5 })(recipient, "/invite"))
    .rejects.toThrow("page budget exhausted");
  expect(shifted.calls.map((url) => url.searchParams.get("start"))).toEqual(["0", "100", "0", "100", "0"]);
  expect(shifted.reads).toEqual([]);
  const empty = mailbox([{ total: 0, messages: [] }]);
  await expect(mailpitMail(empty.request, "https://app.local", { maxPages: 2 })(recipient, "/invite"))
    .rejects.toThrow("page budget exhausted");
  expect(empty.calls).toHaveLength(2);
});

test("stage1-gate: offline Mailpit retries rejected and non2xx index GETs", async () => {
  for (const kind of ["reject", "non2xx"] as const) {
    const fake = mailbox([{ total: 1, messages: [letter("target")] }], { failures: [{ call: 1, kind }] });
    expect(await mailpitMail(fake.request, "https://app.local")(recipient, "/invite")).toBe("https://app.local/invite#t=target");
    expect(fake.calls.map((url) => url.pathname)).toEqual(["/api/v1/messages", "/api/v1/messages", "/api/v1/message/target"]);
  }
});

test("stage1-gate: offline Mailpit retries failed letters only after refreshing the index", async () => {
  for (const kind of ["reject", "non2xx"] as const) {
    const fake = mailbox([{ total: 1, messages: [letter("target")] }], { failures: [{ call: 2, kind }] });
    expect(await mailpitMail(fake.request, "https://app.local")(recipient, "/invite")).toBe("https://app.local/invite#t=target");
    expect(fake.reads).toEqual(["target", "target"]);
    expect(fake.calls.map((url) => url.pathname)).toEqual(["/api/v1/messages", "/api/v1/message/target", "/api/v1/messages", "/api/v1/message/target"]);
  }
  const stale = mailbox([{ total: 1, messages: [letter("deleted")] }, { total: 1, messages: [letter("target")] }],
    { sequential: true, failures: [{ call: 2, kind: "non2xx" }] });
  expect(await mailpitMail(stale.request, "https://app.local")(recipient, "/invite")).toBe("https://app.local/invite#t=target");
  expect(stale.reads).toEqual(["deleted", "target"]);
});

test("stage1-gate: offline Mailpit transient failures preserve the deadline and sanitize diagnostics", async () => {
  const fake = mailbox([{ total: 1, messages: [letter("target")] }], { failures: [{ call: 1, kind: "reject" }] });
  await expect(mailpitMail(fake.request, "https://app.local", { timeoutMs: 10 })(recipient, "/invite"))
    .rejects.toThrow(/^Mailpit matching link missing before deadline$/);
  expect(fake.calls).toHaveLength(1);
});

test("stage1-gate: offline Mailpit restarts retain the original deadline", async () => {
  const realNow = Date.now;
  let now = 0;
  const starts: number[] = [];
  const first = Array.from({ length: 100 }, (_, index) => letter(`id-${index}`));
  const pages = [{ total: 101, messages: first }, { total: 102, messages: [letter("discarded")] },
    { total: 102, messages: first }, { total: 102, messages: [letter("target"), letter("other")] }];
  const request = { get: (value: string) => {
    starts.push(Number(new URL(value).searchParams.get("start")));
    return Promise.resolve({ ok: () => true, json: () => { now += 4; return Promise.resolve(pages[starts.length - 1]); } });
  } } as unknown as APIRequestContext;
  let diagnostic = "resolved";
  Date.now = () => now;
  try {
    await mailpitMail(request, "https://app.local", { timeoutMs: 10 })(recipient, "/invite");
  } catch (error) {
    diagnostic = error instanceof Error ? error.message : "unknown";
  } finally {
    Date.now = realNow;
  }
  expect(diagnostic).toContain("phase=deadline");
  expect(starts).toEqual([0, 100, 0]);
});

test("stage1-gate: offline Mailpit malformed protocol and exhausted retry budgets fail immediately", async () => {
  const malformed = mailbox([{ total: -1, messages: [] }]);
  await expect(mailpitMail(malformed.request, "https://app.local")(recipient, "/invite")).rejects.toThrow();
  expect(malformed.calls).toHaveLength(1);
  const unavailable = mailbox([{ total: 1, messages: [letter("target")] }], { failures: [{ call: 1, kind: "non2xx" }] });
  await expect(mailpitMail(unavailable.request, "https://app.local", { maxPages: 1 })(recipient, "/invite"))
    .rejects.toThrow(/^Mailpit pagination incomplete: page budget exhausted$/);
  expect(unavailable.calls).toHaveLength(1);
});
