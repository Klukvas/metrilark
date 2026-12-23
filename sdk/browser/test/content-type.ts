/** Shared transport assertion for browser e2e and its unit regression tests. */
export function assertPlainUtf8ContentType(contentType: string | undefined): void {
  const match = contentType?.match(/^[ \t]*text\/plain(?:[ \t]*;[ \t]*charset[ \t]*=[ \t]*(?:"utf-8"|utf-8))?[ \t]*$/i);
  if (!match || match[0] !== contentType) {
    throw new Error(`Expected text/plain with optional charset=utf-8; received ${JSON.stringify(contentType)}`);
  }
}
