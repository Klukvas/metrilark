import { readdirSync, readFileSync } from "node:fs";
import { expect, it } from "vitest";
import { SDK_VERSION } from "../src/limits.js";

it("SDK_VERSION equals package.json and fits the sdk query parameter", () => {
  const manifest = JSON.parse(
    readFileSync(new URL("../package.json", import.meta.url), "utf8"),
  ) as {
    version: string;
  };
  expect(SDK_VERSION).toBe(manifest.version);
  expect(SDK_VERSION).toMatch(/^[0-9]+\.[0-9]+\.[0-9]+$/);
  expect(Buffer.byteLength(`node/${SDK_VERSION}`)).toBeLessThanOrEqual(32);
});

it("no SDK source reads files, so a bundled application can run it", () => {
  const directory = new URL("../src/", import.meta.url);
  for (const name of readdirSync(directory).filter((file) => file.endsWith(".ts")))
    expect(readFileSync(new URL(name, directory), "utf8")).not.toMatch(/node:fs|readFileSync/);
});
