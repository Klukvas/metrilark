import { execFileSync } from "node:child_process";
import { fileURLToPath } from "node:url";
import { expect, it } from "vitest";
import { Metrilark } from "../src/index.js";
import { cleanUrl, fingerprintObject, fingerprintTag } from "../src/fingerprint.js";
import { KEY, accepted } from "./helpers.js";
import type { WireRequest } from "../src/types.js";

const inputs = [
  "/u/jane%40example.com%",
  "/u/%GGjane%40example.com",
  "/u/%FFjane%40example.com",
  "/u/jane%40example.com%C3%28",
  "/u/jane%40example.com%E2%82",
  "/u/%EF%BB%BFjane%40example.com%",
  "/u/%40jane%",
  "/u/price%GG",
  "/u/%FFcatalog",
  "/u/price%2Bplus%",
  "/u/jane%2540example.com%",
  "ftp:files.example.com/download",
  "file:C:/download",
  "ws:example.com/download",
  "wss:example.com/download",
  " custom:/download ",
];
const reference = JSON.parse(
  execFileSync(
    "python3",
    [
      "-B",
      "-c",
      `
import json, sys
sys.path.insert(0, sys.argv[1])
from checks.privacy_rules import clean_url
print(json.dumps([clean_url(value) for value in json.load(sys.stdin)]))
`,
      fileURLToPath(new URL("../../../docs/contracts/fixtures", import.meta.url)),
    ],
    { input: JSON.stringify(inputs), encoding: "utf8" },
  ),
) as ReturnType<typeof cleanUrl>[];

it.each(inputs.map((input, index) => ({ input, expected: reference[index] })))(
  "matches normative percent-decoding, fingerprint and public delivery for $input",
  async ({ input, expected }) => {
    expect(expected).toBeDefined();
    expect(cleanUrl(input)).toEqual(expected);
    const event = { name: "download", url: input, occurred_at: "2026-11-14T10:00:00Z" };
    const canonical = { ...event, url: expected?.path ?? "" };
    expect(fingerprintObject(event, "env", "trusted_server")).toEqual(
      fingerprintObject(canonical, "env", "trusted_server"),
    );
    const testKey = new Uint8Array(32);
    expect(fingerprintTag(event, "env", "trusted_server", testKey)).toBe(
      fingerprintTag(canonical, "env", "trusted_server", testKey),
    );
    const requests: WireRequest[] = [];
    const client = new Metrilark({
      backendKey: KEY,
      endpoint: "https://ingest.example/v1/events",
      transport: async (request) => {
        requests.push(request);
        return accepted(request);
      },
    });
    await client.send({ name: "download", url: input });
    expect(JSON.parse(requests[0]?.body ?? "").events[0].url).toBe(expected?.path);
  },
);
