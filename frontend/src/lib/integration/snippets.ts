import { isPublicId } from "./contract-patterns";
import type { IngestOrigin } from "./ingest-origin";
import { SDK_RELEASE, type SdkRelease } from "./sdk-release";

/**
 * Snippets of the connection instruction (4-03 S2), built only from the real
 * SDK: the script path, version and SRI of the built `sdk/browser`
 * (`SDK_RELEASE`) and the `@metrilark/server` API. The contract tests in
 * `tests/contract/` run every snippet against the SDK sources.
 *
 * Browser snippets carry the PublicId alone: the backend key never goes to a
 * browser and the diagnostic token reaches the site through the `#mlk_diag`
 * link (решения 0-14). The server snippet names environment variables, never
 * their values.
 */

export type Stack = "js" | "nextjs" | "server";
/** Stacks of the instruction in screen order; `js` is the default (4-03 R9). */
export const STACKS: readonly Stack[] = ["js", "nextjs", "server"];

export type Snippet = Readonly<{
  stack: Stack;
  language: "html" | "tsx" | "typescript";
  code: string;
  /** Plain sentences shown under the code. */
  notes: readonly string[];
}>;

export type SnippetTarget = Readonly<{
  publicId: string;
  ingestOrigin: IngestOrigin;
  /** Server only: read a diagnostic token for the server check (4-03 R11). */
  withDiagnosticToken?: boolean;
}>;

const EVENTS_PATH = "/v1/events";
const BACKEND_KEY_VARIABLE = "METRILARK_BACKEND_KEY";
const DIAGNOSTIC_TOKEN_VARIABLE = "METRILARK_DIAGNOSTIC_TOKEN";

function plainScript(publicId: string, ingestOrigin: IngestOrigin, release: SdkRelease): Snippet {
  const code = [
    `<script async src="${ingestOrigin}${release.browser.scriptPath}"`,
    `  integrity="${release.browser.integrity}" crossorigin="anonymous"`,
    `  data-project="${publicId}"`,
    `  data-endpoint="${ingestOrigin}${EVENTS_PATH}"></script>`,
  ].join("\n");
  return { stack: "js", language: "html", code, notes: ["Вставьте тег в <head> каждой страницы сайта."] };
}

function nextScript(publicId: string, ingestOrigin: IngestOrigin, release: SdkRelease): Snippet {
  const code = [
    `import Script from "next/script";`,
    ``,
    `export function MetrilarkScript() {`,
    `  return (`,
    `    <Script`,
    `      src="${ingestOrigin}${release.browser.scriptPath}"`,
    `      integrity="${release.browser.integrity}"`,
    `      crossOrigin="anonymous"`,
    `      data-project="${publicId}"`,
    `      data-endpoint="${ingestOrigin}${EVENTS_PATH}"`,
    `      strategy="afterInteractive"`,
    `    />`,
    `  );`,
    `}`,
  ].join("\n");
  return {
    stack: "nextjs",
    language: "tsx",
    code,
    notes: [
      "Добавьте <MetrilarkScript /> в корневой layout.",
      "Переходы между страницами трекер видит сам: вызывать pageview() после навигации Next.js не нужно.",
    ],
  };
}

function serverCode(ingestOrigin: IngestOrigin, withDiagnosticToken: boolean): string {
  const diagnosticSetup = withDiagnosticToken
    ? [
        `const diagnosticToken = process.env.${DIAGNOSTIC_TOKEN_VARIABLE};`,
        `if (!diagnosticToken) throw new Error("Set ${DIAGNOSTIC_TOKEN_VARIABLE}");`,
      ]
    : [];
  return [
    `import { Metrilark } from "@metrilark/server";`,
    ``,
    `const backendKey = process.env.${BACKEND_KEY_VARIABLE};`,
    `if (!backendKey) throw new Error("Set ${BACKEND_KEY_VARIABLE}");`,
    ...diagnosticSetup,
    ``,
    `const metrilark = new Metrilark({`,
    `  backendKey,`,
    `  endpoint: "${ingestOrigin}${EVENTS_PATH}",`,
    ...(withDiagnosticToken ? [`  diagnosticToken,`] : []),
    `});`,
    ``,
    `await metrilark.send({ name: "signup" });`,
  ].join("\n");
}

function serverSnippet(ingestOrigin: IngestOrigin, withDiagnosticToken: boolean, release: SdkRelease): Snippet {
  const unpublished = release.server.isPublished ? [] : [`SDK ${release.server.version} ещё не опубликован в npm.`];
  return {
    stack: "server",
    language: "typescript",
    code: serverCode(ingestOrigin, withDiagnosticToken),
    notes: [
      `Ключ — в настройках проекта: его видят только owner и admin, у каждой среды свой. Передайте его через ${BACKEND_KEY_VARIABLE}.`,
      "Не вставляйте ключ в браузер: он только для вашего сервера.",
      ...unpublished,
    ],
  };
}

/** The browser tag as the start page shows it: the shape and the version are the release's, the project's own values are placeholders. */
export function sampleBrowserTag(projectPlaceholder: string, release: SdkRelease = SDK_RELEASE): string {
  const shortened = { ...release, browser: { ...release.browser, integrity: "sha384-…" } };
  return plainScript(projectPlaceholder, "https://ingest.example" as IngestOrigin, shortened).code;
}

/** The snippet of a stack, or null when `publicId` is not a PublicId the API returns. */
export function buildSnippet(stack: Stack, target: SnippetTarget, release: SdkRelease = SDK_RELEASE): Snippet | null {
  const { publicId, ingestOrigin, withDiagnosticToken = false } = target;
  switch (stack) {
    case "js":
      return isPublicId(publicId) ? plainScript(publicId, ingestOrigin, release) : null;
    case "nextjs":
      return isPublicId(publicId) ? nextScript(publicId, ingestOrigin, release) : null;
    case "server":
      return serverSnippet(ingestOrigin, withDiagnosticToken, release);
  }
}
