"use client";

import { RealtimeView } from "@/components/realtime/realtime-view";
import { ProjectServiceFrame } from "@/components/settings/project-service-frame";
import { REALTIME_TITLE } from "@/lib/settings/settings-routes";

/**
 * «Недавняя активность» (4-13 S7): pageviews of the last 30 minutes for the
 * environment of the context bar. A refresh updates the view in place, so
 * focus and the environment stay; another environment is another scope.
 */
export function RealtimeScreen({ organizationId, projectId }: { readonly organizationId: string; readonly projectId: string }) {
  return <ProjectServiceFrame organizationId={organizationId} projectId={projectId} title={REALTIME_TITLE}>
    {({ scope, project }) => <RealtimeView key={scope.environment} scope={scope} timezone={project.timezone} />}
  </ProjectServiceFrame>;
}
