import type { Metadata } from "next";

import { PROPERTY_KEYS_TITLE } from "@/lib/settings/settings-routes";
import { parsePropertyDeletionId } from "@/lib/url/ids";

import { PropertyKeysScreen } from "./property-keys-screen";

export const metadata: Metadata = { title: PROPERTY_KEYS_TITLE };

export default async function PropertyKeysPage({ params, searchParams }: {
  readonly params: Promise<{ org: string; project: string }>;
  readonly searchParams: Promise<Readonly<Record<string, string | readonly string[] | undefined>>>;
}) {
  const { org, project } = await params;
  const { deletion } = await searchParams;
  // A malformed `?deletion=` names no deletion (R7): the registry shows as is.
  const deletionId = typeof deletion === "string" ? parsePropertyDeletionId(deletion) : null;
  return <PropertyKeysScreen organizationId={org} projectId={project} deletionId={deletionId} />;
}
