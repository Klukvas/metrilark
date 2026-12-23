// Native email validation rejects Unicode domains accepted by the API.
// Leave normalization and full validation to the server; require only an @ here.
export const EMAIL_INPUT_PROPS = {
  type: "text",
  inputMode: "email",
  autoCapitalize: "none",
  spellCheck: false,
  pattern: ".*@.*",
  required: true,
} as const;
