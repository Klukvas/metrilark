export type Properties = Readonly<Record<string, string | number | boolean>>;
export type ClientEvent = Readonly<{ schema_version: 1; event_id: string; name: string; occurred_at: string; url?: string; referrer?: string; properties?: Properties; pageview_id?: string; engaged_ms?: number }>;
export type Result = Readonly<{ index: number; event_id?: string; status: 'accepted' | 'duplicate' | 'conflict' | 'rejected'; code?: string; details?: Readonly<{ fields: readonly Readonly<{ path: string; code: string }>[] }>; accepted_at?: string; original_event_id?: string }>;
export type Notice = Readonly<{ event_id?: string; status: Result['status'] | 'dropped' | 'stopped' | 'warning'; code?: string; index?: number; details?: Result['details']; accepted_at?: string; original_event_id?: string }>;
export type Options = Readonly<{ project: string; endpoint: string; mode?: 'auto' | 'manual'; debug?: boolean; onResult?: (notice: Notice) => void }>;

export type PrivacyDiagnostics = Readonly<{ excludedUrlParameters: number; omittedUrls: number }>;
