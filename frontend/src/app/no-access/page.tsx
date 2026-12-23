import type { Metadata } from "next";

import { NoAccess } from "@/components/shell/no-access";
import { SessionWatcher } from "@/lib/session/session-watcher";

export const metadata: Metadata = { title: "Нет доступа" };

export default function NoAccessPage() {
  return <><SessionWatcher /><main id="main"><NoAccess /></main></>;
}
