import type { Metadata } from "next";

import { configuredIngestOrigin } from "@/lib/integration/ingest-origin";

import { IntegrationScreen } from "./integration-screen";

export const metadata: Metadata = { title: "Подключение и диагностика" };

export default async function IntegrationPage({ params }: { readonly params: Promise<{ org: string; project: string }> }) {
  const { org, project } = await params;
  // Read per request on the server; METRILARK_MOCK_API is the build-time constant of next.config.ts.
  const ingestOrigin = configuredIngestOrigin({ METRILARK_INGEST_ORIGIN: process.env.METRILARK_INGEST_ORIGIN, METRILARK_MOCK_API: process.env.METRILARK_MOCK_API });
  return <IntegrationScreen organizationId={org} projectId={project} ingestOrigin={ingestOrigin} />;
}
