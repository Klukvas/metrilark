/**
 * Identifier and host formats of the OpenAPI contract the connection screen
 * builds links and snippets from. The screen puts only values that match them
 * into a URL or a snippet, so nothing else can ride along.
 */

/** `Hostname`: lower case, punycode, at least two labels, no scheme or port. */
const HOSTNAME = /^[a-z0-9]([a-z0-9-]{0,61}[a-z0-9])?(\.[a-z0-9]([a-z0-9-]{0,61}[a-z0-9])?)+$/;
const HOSTNAME_MAX_LENGTH = 253;

/** `PublicId` as the API returns it (lower case). */
const PUBLIC_ID = /^mlk_(prod|stg)_pk_[0-9a-hjkmnp-tv-z]{33}$/;

/** `DiagnosticTokenValue`. */
const DIAGNOSTIC_TOKEN = /^mlk_(prod|stg)_dt_[0-9a-hjkmnp-tv-z]{33}$/;

export const isHostname = (value: string): boolean => value.length <= HOSTNAME_MAX_LENGTH && HOSTNAME.test(value);
export const isPublicId = (value: string): boolean => PUBLIC_ID.test(value);
export const isDiagnosticToken = (value: string): boolean => DIAGNOSTIC_TOKEN.test(value);
