/**
 * The 4-13 service screens (R2): «Недавняя активность» in the project's
 * section of the sidebar; the key registry and the export as tabs of the
 * project's settings; the audit journal under the organization's settings,
 * linked for the owner only. Plain values, so server pages can use them too
 * (`metadata` cannot import from a "use client" module).
 */

export const REALTIME_TITLE = "Недавняя активность";
export const PROJECT_SETTINGS_TITLE = "Настройки проекта";
export const PROPERTY_KEYS_TITLE = "Ключи свойств";
export const EXPORTS_TITLE = "Экспорт";
export const AUDIT_TITLE = "Журнал аудита";

const projectBase = (organizationId: string, projectId: string): string => `/o/${organizationId}/p/${projectId}`;

export const realtimeHref = (organizationId: string, projectId: string): string => `${projectBase(organizationId, projectId)}/realtime`;
export const projectSettingsHref = (organizationId: string, projectId: string): string => `${projectBase(organizationId, projectId)}/settings`;
export const propertyKeysHref = (organizationId: string, projectId: string): string => `${projectBase(organizationId, projectId)}/settings/properties`;
export const exportsHref = (organizationId: string, projectId: string): string => `${projectBase(organizationId, projectId)}/settings/exports`;
export const auditHref = (organizationId: string): string => `/o/${organizationId}/settings/audit`;
