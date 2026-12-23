/**
 * Start-up guard: a mock build (answers from fixtures, 1-07 council Q3) runs
 * only where it is explicitly allowed. Any other or a missing METRILARK_ENV
 * stops the process, so a forgotten variable cannot put mocks in front of
 * users.
 */
const MOCK_ENVIRONMENTS: ReadonlySet<string> = new Set(["development", "test"]);

export function register(): void {
  const environment = process.env.METRILARK_ENV ?? "";
  if (process.env.METRILARK_MOCK_API === "1" && !MOCK_ENVIRONMENTS.has(environment)) {
    throw new Error(
      `Mock build of the dashboard runs only with METRILARK_ENV=development or test, got "${environment}"`,
    );
  }
}
