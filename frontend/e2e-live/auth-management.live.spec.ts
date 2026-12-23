import { randomUUID } from "node:crypto";
import { test } from "@playwright/test";
import { authManagementFlow } from "../e2e-shared/auth-management-flow";
import { mailpitMail } from "./mailpit";

test("live API: auth and organization management journey", async ({ page, request, baseURL }) => {
  const suffix = randomUUID();
  await authManagementFlow(page, mailpitMail(request, baseURL ?? "https://app.metrilark.localhost:8443"), {
    email: `owner-${suffix}@example.com`, inviteEmail: `invite-${suffix}@example.com`,
    password: "Velvet islands carry amber 42", suffix,
  });
});
