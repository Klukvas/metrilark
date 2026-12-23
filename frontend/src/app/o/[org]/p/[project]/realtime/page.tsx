import type { Metadata } from "next";

import { REALTIME_TITLE } from "@/lib/settings/settings-routes";

import { RealtimeScreen } from "./realtime-screen";

export const metadata: Metadata = { title: REALTIME_TITLE };

export default async function RealtimePage({ params }: { readonly params: Promise<{ org: string; project: string }> }) {
  const { org, project } = await params;
  return <RealtimeScreen organizationId={org} projectId={project} />;
}
