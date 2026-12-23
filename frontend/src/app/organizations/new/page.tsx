import type { Metadata } from "next";

import { OrganizationCreate } from "@/components/management/organization-create";
import { SessionWatcher } from "@/lib/session/session-watcher";

export const metadata: Metadata = { title: "Новая организация" };

export default function NewOrganizationPage() {
  return <><SessionWatcher /><main id="main"><OrganizationCreate /></main></>;
}
