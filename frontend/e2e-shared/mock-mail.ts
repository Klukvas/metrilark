import { expect, type Page } from "@playwright/test";
import { z } from "zod";
import type { MailSource } from "./auth-management-flow";

const mailSchema = z.array(z.object({ recipient: z.string(), path: z.string(), token: z.string() }));
export function mockMail(page: Page): MailSource {
  return async (recipient, path) => {
    if (path === "/invite") await expect(page.getByText(/Ожидает принятия · В очереди/)).toBeVisible();
    const entries = mailSchema.parse(await page.evaluate(() => JSON.parse(sessionStorage.getItem("mlk_mock_mail") ?? "[]") as unknown));
    const entry = entries.findLast((item) => item.recipient === recipient && item.path === path);
    expect(entry, `Mock mail for ${recipient} ${path}`).toBeDefined();
    if (!entry) throw new Error("Mock mailbox message missing");
    return `${entry.path}#t=${encodeURIComponent(entry.token)}`;
  };
}
