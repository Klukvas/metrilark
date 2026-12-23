import type { Metadata } from "next";

import { FunnelsScreen } from "./funnels-screen";

export const metadata: Metadata = { title: "Воронки" };

export default async function FunnelsPage({ params }: { readonly params: Promise<{ org: string; project: string }> }) {
  // Both ids are validated by the parent layouts before this renders.
  const { org, project } = await params;
  return <FunnelsScreen organizationId={org} projectId={project} />;
}
