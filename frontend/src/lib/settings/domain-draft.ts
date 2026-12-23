/**
 * A project domain as the settings form checks it before saving (OpenAPI
 * `DomainInput`: 1–253 characters without whitespace, at most 20 per project).
 * Whether it is a host, a public suffix or a single label is the API's call:
 * its `/domains/<i>` errors land at the same field.
 */

export const MAX_DOMAINS = 20;
export const DOMAIN_MAX_LENGTH = 253;

export function domainError(value: string): string | undefined {
  const domain = value.trim();
  if (domain === "") return "Заполните поле или удалите строку.";
  if (/\s/.test(domain)) return "Домен — без пробелов, например example.com.";
  return domain.length > DOMAIN_MAX_LENGTH ? `Домен — не длиннее ${DOMAIN_MAX_LENGTH} символов.` : undefined;
}
