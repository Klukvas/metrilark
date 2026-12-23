import type { Metadata } from "next";

import { OverviewScreen } from "./overview-screen";

export const metadata: Metadata = { title: "Обзор" };

export default async function OverviewPage({ params }: { readonly params: Promise<{ org: string; project: string }> }) {
  // Both ids are validated by the parent layouts before this renders.
  const { org, project } = await params;
  return <OverviewScreen organizationId={org} projectId={project} />;
}
