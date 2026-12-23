import type { Locator, Page } from "@playwright/test";

/** Project identity in the report content, independently of the switcher. */
export function gateProjectContent(page: Pick<Page, "getByRole">, name: string): Locator {
  return page.getByRole("main").getByRole("paragraph").filter({ hasText: new RegExp(`^${name.replace(/[.*+?^${}()|[\]\\]/g, "\\$&")}$`) });
}

/** Select only the invitation form's role, not a member's role. */
export function gateInvitationRole(page: Pick<Page, "getByRole" | "locator">): Locator {
  return page.locator("form").filter({ has: page.getByRole("button", { name: "Отправить приглашение", exact: true }) }).getByRole("combobox");
}
