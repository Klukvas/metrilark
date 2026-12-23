// Well-formed PublicIds for tests: the SDK checks the format of the contract
// (`^mlk_(prod|stg)_pk_[0-9a-hjkmnp-tv-z]{33}$`); CRC stays the server's.
const ALPHABET = '0123456789abcdefghjkmnpqrstvwxyz';
export const TEST_PUBLIC_ID = 'mlk_prod_pk_00000000000000000000000000000test';
/** A distinct, well-formed PublicId per seed. */
export function publicId(seed: string | number): string {
  const body = Array.from(String(seed), character => ALPHABET[character.charCodeAt(0) % ALPHABET.length]).join('');
  return `mlk_prod_pk_${body.slice(-33).padStart(33, '0')}`;
}
export const TEST_DIAGNOSTIC_TOKEN = 'mlk_prod_dt_00000000000000000000000000000test';
