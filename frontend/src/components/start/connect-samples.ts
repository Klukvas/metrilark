import { sampleBrowserTag } from "@/lib/integration/snippets";

/** Placeholders only: the cabinet shows the same tag with the project's own values. */
export const PROJECT_PLACEHOLDER = "ИДЕНТИФИКАТОР_ПРОЕКТА";
export const BROWSER_SAMPLE = sampleBrowserTag(PROJECT_PLACEHOLDER);

/** Every event has its own id and time. A real time here would age: the server refuses events older than 72 hours. */
export const SERVER_EVENT_PLACEHOLDERS = { event_id: "НОВЫЙ_UUID", occurred_at: "ВРЕМЯ_СОБЫТИЯ_UTC" } as const;

export const SERVER_SAMPLE_BODY = {
  schema_version: 1,
  event_id: SERVER_EVENT_PLACEHOLDERS.event_id,
  name: "order_paid",
  occurred_at: SERVER_EVENT_PLACEHOLDERS.occurred_at,
  business_key: "order-1001",
  properties: { plan: "pro" },
} as const;

export const KEY_PLACEHOLDER = "СЕРВЕРНЫЙ_КЛЮЧ";

/** The request itself, not the server SDK: the package is not on npm yet. */
export const SERVER_SAMPLE = `POST https://ingest.example/v1/events
Authorization: Bearer ${KEY_PLACEHOLDER}
Content-Type: application/json

${JSON.stringify(SERVER_SAMPLE_BODY, null, 2)}`;
