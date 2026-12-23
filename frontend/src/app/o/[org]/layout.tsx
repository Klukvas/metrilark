import { cookies } from "next/headers";
import { notFound } from "next/navigation";
import type { ReactNode } from "react";

import { AppShell } from "@/components/shell/app-shell";
import { parseTheme, THEME_COOKIE } from "@/lib/theme/theme";
import { parseOrganizationId } from "@/lib/url/ids";

export default async function OrganizationLayout({
  children,
  params,
}: {
  readonly children: ReactNode;
  readonly params: Promise<{ org: string }>;
}) {
  const { org } = await params;
  const organizationId = parseOrganizationId(org);
  if (organizationId === null) {
    notFound();
  }
  const theme = parseTheme((await cookies()).get(THEME_COOKIE)?.value);
  return (
    <AppShell organizationId={organizationId} theme={theme}>
      {children}
    </AppShell>
  );
}
