import type { APIRequestContext } from "@playwright/test";
import { z } from "zod";
import type { MailSource } from "../e2e-shared/auth-management-flow";
import { gateBeforeDeadline } from "../e2e-shared/gate-observation-deadline";

const messagesSchema = z.object({ total: z.number().int().nonnegative(), messages: z.array(z.object({
  ID: z.string(), To: z.array(z.object({ Address: z.string() })),
})) });
const messageSchema = z.object({ Text: z.string(), HTML: z.string() });
type MailBudget = { readonly deadline: number; readonly maxPages: number; pages: number };
class TransientMailReadFailure extends Error {
  constructor() { super("Mailpit read temporarily unavailable"); }
}

async function readMail(request: APIRequestContext, url: string, budget: MailBudget): Promise<unknown> {
  const response = await gateBeforeDeadline(
    async () => {
      try { return await request.get(url, { timeout: Math.max(1, budget.deadline - Date.now()) }); }
      catch { return undefined; }
    }, budget.deadline);
  if (!response?.ok()) throw new TransientMailReadFailure();
  return gateBeforeDeadline(async () => { const payload: unknown = await response.json(); return payload; }, budget.deadline);
}

async function inventory(request: APIRequestContext, mailpit: string, budget: MailBudget) {
  let messages = new Map<string, z.infer<typeof messagesSchema>["messages"][number]>();
  let total: number | undefined;
  let start = 0;
  while (budget.pages < budget.maxPages) {
    budget.pages += 1;
    const page = messagesSchema.parse(await readMail(request, `${mailpit}/api/v1/messages?start=${start}&limit=100`, budget));
    if (total !== undefined && page.total !== total) {
      messages = new Map(); total = undefined; start = 0;
      continue;
    }
    total = page.total;
    for (const message of page.messages) if (!messages.has(message.ID)) messages.set(message.ID, message);
    if (start + page.messages.length >= total) {
      if (messages.size >= total) return [...messages.values()];
    } else if (page.messages.length) {
      start += 100;
      continue;
    }
    // Offset shifts invalidate the whole pass without renewing either budget.
    messages = new Map(); total = undefined; start = 0;
  }
  throw new Error("Mailpit pagination incomplete: page budget exhausted");
}

function matchingLink(message: z.infer<typeof messageSchema>, path: string): URL | undefined {
  const candidates = `${message.Text}\n${message.HTML}`.match(/https?:\/\/[^\s<>"']+/g) ?? [];
  return candidates.map((candidate) => new URL(candidate.replaceAll("&amp;", "&")))
    .find((url) => url.pathname === path && url.hash.startsWith("#t="));
}

/** Read all letters in index order; never purge a shared developer mailbox. */
export function mailpitMail(request: APIRequestContext, appOrigin: string,
  options: { readonly timeoutMs?: number; readonly maxPages?: number } = {}): MailSource {
  const mailpit = process.env.METRILARK_LIVE_MAILPIT_URL ?? "http://127.0.0.1:8025";
  return async (recipient, path) => {
    const budget = { deadline: Date.now() + (options.timeoutMs ?? 60_000), maxPages: options.maxPages ?? 100, pages: 0 };
    const inspected = new Set<string>();
    let attempts = 0;
    while (Date.now() < budget.deadline) {
      try {
        for (const entry of await inventory(request, mailpit, budget)) {
          if (inspected.has(entry.ID) || !entry.To.some((address) => address.Address.toLowerCase() === recipient.toLowerCase())) continue;
          const message = messageSchema.parse(await readMail(request, `${mailpit}/api/v1/message/${encodeURIComponent(entry.ID)}`, budget));
          inspected.add(entry.ID);
          const link = matchingLink(message, path);
          if (link) return new URL(`${link.pathname}${link.hash}`, appOrigin).href;
        }
      } catch (error) {
        if (!(error instanceof TransientMailReadFailure)) throw error;
        if (budget.pages >= budget.maxPages) throw new Error("Mailpit pagination incomplete: page budget exhausted");
      }
      const interval = [250, 500, 1000][Math.min(attempts, 2)] ?? 1000;
      attempts += 1;
      await new Promise((resolve) => setTimeout(resolve, Math.min(interval, Math.max(0, budget.deadline - Date.now()))));
    }
    throw new Error("Mailpit matching link missing before deadline");
  };
}
