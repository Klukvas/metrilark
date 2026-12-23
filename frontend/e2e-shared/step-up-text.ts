/**
 * What the step-up dialog's polite live region says once the password is
 * accepted (`src/lib/actions/step-up.tsx`; QA 4-13 D-2, fe3a729a7: one
 * announcement, «Пароль принят.»). The visible paragraph keeps
 * «Пароль подтверждён. Повторите исходное действие.», but `getByRole("status")`
 * reads the region, so every journey that answers a step-up waits for this.
 */
export const STEP_UP_ACCEPTED_STATUS = "Пароль принят.";
