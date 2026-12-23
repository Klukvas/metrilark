import type { Metadata } from "next";

import { EventsScreen } from "./events-screen";

export const metadata: Metadata = { title: "События" };

export default async function EventsPage({ params }: { readonly params: Promise<{ org: string; project: string }> }) {
  // Both ids are validated by the parent layouts before this renders.
  const { org, project } = await params;
  return <EventsScreen organizationId={org} projectId={project} />;
}
