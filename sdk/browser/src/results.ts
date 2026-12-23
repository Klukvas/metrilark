import { LIMITS } from './limits';
import type { ClientEvent, Result } from './types';
const STATUSES = ['accepted', 'duplicate', 'conflict', 'rejected'];
const CODES = ['event_conflict', 'invalid_payload', 'payload_too_large', 'invalid_occurred_at', 'event_too_old', 'hostname_not_allowed', 'event_name_blocked', 'business_key_duplicate'];

const object = (value: unknown): value is Record<string, unknown> => typeof value === 'object' && value !== null && !Array.isArray(value);
/** Reject partial/misaligned acknowledgements: never discard an unacknowledged event. */
export function parseResults(value: unknown, events: readonly ClientEvent[]): readonly Result[] | undefined {
  if (!object(value) || !Array.isArray(value.results) || value.results.length !== events.length || value.batch_id !== undefined && typeof value.batch_id !== 'string') return undefined;
  const seen = new Set<number>();
  for (const result of value.results) {
    if (!object(result)) return undefined;
    const { index, status, event_id, code, details, accepted_at, original_event_id } = result;
    if (typeof index !== 'number' || !Number.isInteger(index) || index < 0 || index >= events.length || seen.has(index) || typeof status !== 'string' || !STATUSES.includes(status)) return undefined;
    if (code !== undefined && typeof code !== 'string') return undefined;
    const unknownCode = typeof code === 'string' && !CODES.includes(code);
    seen.add(index);
    if (event_id !== undefined ? event_id !== events[index]?.event_id : !(status === 'rejected' && ['invalid_payload', 'payload_too_large'].includes(String(code)))) return undefined;
    if (!unknownCode && (status === 'conflict' && code !== 'event_conflict' || status === 'rejected' && !['invalid_payload', 'payload_too_large', 'invalid_occurred_at', 'event_too_old', 'hostname_not_allowed', 'event_name_blocked'].includes(String(code))
      || status === 'accepted' && code !== undefined || status === 'duplicate' && code !== undefined && code !== 'business_key_duplicate')) return undefined;
    if (accepted_at !== undefined && (typeof accepted_at !== 'string' || !/^\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}(?:\.\d{1,9})?(?:Z|[+-]\d{2}:\d{2})$/.test(accepted_at) || !Number.isFinite(Date.parse(accepted_at)) || !['accepted', 'duplicate'].includes(String(status)))) return undefined;
    if (original_event_id !== undefined && (typeof original_event_id !== 'string' || original_event_id.length < LIMITS.eventIdMinLength || original_event_id.length > LIMITS.eventIdMaxLength || /[^A-Za-z0-9_-]/.test(original_event_id) || code !== 'business_key_duplicate' && !(status === 'duplicate' && unknownCode))) return undefined;
    if (details !== undefined) {
      if (status !== 'rejected' || code !== 'invalid_payload' && !unknownCode || !object(details) || !Array.isArray(details.fields) || details.fields.length > LIMITS.resultFields) return undefined;
      if (details.fields.some(field => !object(field) || typeof field.path !== 'string' || !/^\/(?:[^~]|~[01])*$/.test(field.path) || typeof field.code !== 'string' || !/^[a-z][a-z0-9_]{0,63}$/.test(field.code))) return undefined;
    }
  }
  // Expand-only server fields must neither invalidate ACKs nor escape into notices.
  return (value.results as Result[]).map(({ index, event_id, status, code, details, accepted_at, original_event_id }) => ({
    index, status,
    ...(event_id !== undefined ? { event_id } : {}),
    ...(code !== undefined ? { code } : {}),
    ...(details !== undefined ? { details: { fields: details.fields.map(({ path, code }) => ({ path, code })) } } : {}),
    ...(accepted_at !== undefined ? { accepted_at } : {}),
    ...(original_event_id !== undefined ? { original_event_id } : {}),
  }));
}
