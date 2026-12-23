import type { Metadata } from "next";

import { EXPORTS_TITLE } from "@/lib/settings/settings-routes";

import { ExportsScreen } from "./exports-screen";

export const metadata: Metadata = { title: EXPORTS_TITLE };

export default async function ExportsPage({ params }: { readonly params: Promise<{ org: string; project: string }> }) {
  const { org, project } = await params;
  return <ExportsScreen organizationId={org} projectId={project} />;
}
