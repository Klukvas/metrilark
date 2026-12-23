import { test } from "@playwright/test";
import { authManagementFlow } from "../e2e-shared/auth-management-flow";
import { mockMail } from "../e2e-shared/mock-mail";

test("registration, login, organization, project, one-time key and team invitation", async ({ page }) => {
  await authManagementFlow(page, mockMail(page), {
    email: "journey@example.com", inviteEmail: "colleague@example.com", password: "Velvet islands carry amber 42", suffix: "mock",
  });
});
