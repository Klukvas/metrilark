import ids from "@fixtures/vectors/ids.json";
import { describe, expect, it } from "vitest";

import { ingestOriginFrom } from "@/lib/integration/ingest-origin";
import { SDK_RELEASE, type SdkRelease } from "@/lib/integration/sdk-release";
import { STACKS, buildSnippet, type Stack } from "@/lib/integration/snippets";

function vector(id: string): string {
  const found = [...ids.public_ids, ...ids.secret_keys].find((item) => item.id === id);
  if (found === undefined) throw new Error(`The shared identifier vector ${id} is missing`);
  return found.input;
}

const PUBLIC_ID = vector("pk-prod-zero");
const INGEST = ingestOriginFrom({ METRILARK_INGEST_ORIGIN: "https://ingest.example.com" });
const RELEASE: SdkRelease = {
  browser: { version: "0.1.0", scriptPath: "/js/v0.1.0/script.js", integrity: `sha384-${"A".repeat(64)}` },
  server: { packageName: "@metrilark/server", version: "0.1.0", isPublished: false },
};
const target = { publicId: PUBLIC_ID, ingestOrigin: INGEST };
const BROWSER_STACKS: readonly Stack[] = ["js", "nextjs"];
/** Any backend key or diagnostic token of the contract (ADR-0003 п. 10). */
const SECRET = /mlk_[a-z]+_(sk|dt)_/i;

describe("buildSnippet", () => {
  it("offers the three stacks of the instruction (4-03 R9)", () => {
    expect(STACKS).toEqual(["js", "nextjs", "server"]);
  });

  it("writes the script tag of sdk/browser/README.md for plain JavaScript", () => {
    expect(buildSnippet("js", target, RELEASE)?.code).toBe(
      [
        `<script async src="https://ingest.example.com/js/v0.1.0/script.js"`,
        `  integrity="sha384-${"A".repeat(64)}" crossorigin="anonymous"`,
        `  data-project="${PUBLIC_ID}"`,
        `  data-endpoint="https://ingest.example.com/v1/events"></script>`,
      ].join("\n"),
    );
  });

  it("gives next/script the same attributes after hydration, and says SPA navigation needs nothing", () => {
    const snippet = buildSnippet("nextjs", target, RELEASE);
    expect(snippet?.language).toBe("tsx");
    expect(snippet?.code).toContain('import Script from "next/script";');
    for (const attribute of [
      'src="https://ingest.example.com/js/v0.1.0/script.js"',
      `integrity="sha384-${"A".repeat(64)}"`,
      'crossOrigin="anonymous"',
      `data-project="${PUBLIC_ID}"`,
      'data-endpoint="https://ingest.example.com/v1/events"',
      'strategy="afterInteractive"',
    ]) expect(snippet?.code).toContain(attribute);
    expect(snippet?.notes.join(" ")).toMatch(/pageview\(\)/);
  });

  it("reads the backend key on the server from the environment and never asks for the key itself", () => {
    const snippet = buildSnippet("server", target, RELEASE);
    expect(snippet?.language).toBe("typescript");
    expect(snippet?.code).toContain('import { Metrilark } from "@metrilark/server";');
    expect(snippet?.code).toContain("process.env.METRILARK_BACKEND_KEY");
    expect(snippet?.code).toContain('endpoint: "https://ingest.example.com/v1/events"');
    expect(snippet?.code).not.toContain("diagnosticToken");
    expect(snippet?.code).not.toMatch(SECRET);
    const notes = snippet?.notes.join(" ") ?? "";
    expect(notes).toMatch(/owner/);
    expect(notes).toMatch(/admin/);
    expect(notes).toMatch(/не вставляйте ключ в браузер/i);
  });

  it("says the server SDK is not in npm yet, and stops saying it once published", () => {
    expect(buildSnippet("server", target, RELEASE)?.notes.join(" ")).toMatch(/SDK 0\.1\.0 ещё не опубликован в npm/);
    const published = { ...RELEASE, server: { ...RELEASE.server, isPublished: true } };
    expect(buildSnippet("server", target, published)?.notes.join(" ")).not.toMatch(/не опубликован/);
  });

  it("passes the diagnostic token to the server SDK through the environment only", () => {
    const snippet = buildSnippet("server", { ...target, withDiagnosticToken: true }, RELEASE);
    expect(snippet?.code).toContain("process.env.METRILARK_DIAGNOSTIC_TOKEN");
    expect(snippet?.code).toContain("diagnosticToken,");
    expect(snippet?.code).not.toMatch(SECRET);
  });

  it("asks for no diagnostic token in the browser: the check link carries it (решения 0-14)", () => {
    for (const stack of BROWSER_STACKS) {
      expect(buildSnippet(stack, { ...target, withDiagnosticToken: true }, RELEASE)).toEqual(buildSnippet(stack, target, RELEASE));
    }
  });

  it.each([
    ["a backend key", vector("sk-prod-zero")],
    ["a diagnostic token", vector("dt-prod")],
    ["an upper-case public id (not what the API returns)", vector("pk-upper")],
    ["a short public id", vector("pk-short")],
    ["markup", `${PUBLIC_ID}"><script>alert(1)</script>`],
    ["an empty value", ""],
  ])("refuses a browser snippet for %s instead of the public id", (_name, publicId) => {
    for (const stack of BROWSER_STACKS) expect(buildSnippet(stack, { ...target, publicId }, RELEASE)).toBeNull();
  });

  it("puts no backend key or diagnostic token in any snippet", () => {
    for (const stack of STACKS) {
      for (const withDiagnosticToken of [false, true]) {
        const snippet = buildSnippet(stack, { ...target, withDiagnosticToken }, RELEASE);
        expect(snippet?.code).not.toMatch(SECRET);
        expect(snippet?.notes.join(" ")).not.toMatch(SECRET);
      }
    }
  });

  it("uses the committed SDK release by default", () => {
    expect(buildSnippet("js", target)?.code).toContain(`${INGEST}${SDK_RELEASE.browser.scriptPath}`);
    expect(buildSnippet("js", target)?.code).toContain(`integrity="${SDK_RELEASE.browser.integrity}"`);
  });
});

describe("SDK_RELEASE", () => {
  it("is a versioned script path with a SHA-384 SRI", () => {
    expect(SDK_RELEASE.browser.scriptPath).toBe(`/js/v${SDK_RELEASE.browser.version}/script.js`);
    expect(SDK_RELEASE.browser.integrity).toMatch(/^sha384-[A-Za-z0-9+/]{64}$/);
    expect(SDK_RELEASE.server.packageName).toBe("@metrilark/server");
  });
});
