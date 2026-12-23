import type { Metadata } from "next";

import { GoalsScreen } from "./goals-screen";

export const metadata: Metadata = { title: "Цели" };

export default async function GoalsPage({ params }: { readonly params: Promise<{ org: string; project: string }> }) {
  // Both ids are validated by the parent layouts before this renders.
  const { org, project } = await params;
  return <GoalsScreen organizationId={org} projectId={project} />;
}
