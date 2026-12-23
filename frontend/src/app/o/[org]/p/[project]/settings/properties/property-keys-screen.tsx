"use client";

import { PropertyRegistry } from "@/components/properties/property-registry";
import { ProjectServiceFrame } from "@/components/settings/project-service-frame";
import { PROPERTY_KEYS_TITLE } from "@/lib/settings/settings-routes";

/** «Ключи свойств» (4-13 S7): the registry of the context bar's environment and the key deletion `?deletion=` names. */
export function PropertyKeysScreen({ organizationId, projectId, deletionId }: {
  readonly organizationId: string; readonly projectId: string; readonly deletionId: string | null;
}) {
  return <ProjectServiceFrame organizationId={organizationId} projectId={projectId} title={PROPERTY_KEYS_TITLE} hasTabs>
    {({ scope }) => <PropertyRegistry key={scope.environment} scope={scope} deletionId={deletionId} hasHeading={false} />}
  </ProjectServiceFrame>;
}
