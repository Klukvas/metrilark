import type { Metadata } from "next";

import { NewFunnelScreen } from "./new-funnel-screen";

export const metadata: Metadata = { title: "Новая воронка" };

export default async function NewFunnelPage({ params }: { readonly params: Promise<{ org: string; project: string }> }) {
  // Both ids are validated by the parent layouts before this renders.
  const { org, project } = await params;
  return <NewFunnelScreen organizationId={org} projectId={project} />;
}
