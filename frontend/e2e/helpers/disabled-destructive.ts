import { expect, type Page } from "@playwright/test";

/**
 * The disabled sole-owner «Выйти из организации» must not keep the destructive colour. Pixels did not notice that
 * change (the difference is under the screenshot threshold), so the computed colour is compared with the one the
 * destructive token gives an enabled control.
 */
export async function expectDisabledLeaveIsNotDestructive(page: Page): Promise<void> {
  const leave = page.getByRole("button", { name: "Выйти из организации", exact: true });
  await expect(leave).toBeDisabled();
  const colours = await leave.evaluate((button) => {
    const probe = document.createElement("span");
    probe.className = "text-danger";
    button.after(probe);
    const destructive = getComputedStyle(probe).color;
    probe.remove();
    return { disabled: getComputedStyle(button).color, destructive };
  });
  expect(colours.disabled).not.toBe(colours.destructive);
}
