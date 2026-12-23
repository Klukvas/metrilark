import type { Metadata } from "next";
import { notFound } from "next/navigation";

import { parseFunnelId } from "@/lib/url/ids";

import { FunnelScreen } from "./funnel-screen";

export const metadata: Metadata = { title: "Воронка" };

export default async function FunnelPage({ params }: { readonly params: Promise<{ org: string; project: string; funnel: string }> }) {
  // Organization and project ids are validated by the parent layouts before this renders.
  const { org, project, funnel } = await params;
  const funnelId = parseFunnelId(funnel);
  // A segment that is not a funnel id is a missing page, decided before any request.
  if (funnelId === null) notFound();
  return <FunnelScreen key={funnelId} organizationId={org} projectId={project} funnelId={funnelId} />;
}
