import { describe, expect, it } from "vitest";
import { loadConfig } from "../src/config.js";
import { ORG, TOKEN } from "./mock-api.js";

const env = {
  METRILARK_API_URL: "https://app.example.invalid",
  METRILARK_READ_TOKEN: TOKEN,
  METRILARK_ORG: ORG,
};

describe("configuration", () => {
  it.each([
    ["https://app.example.invalid", "https://app.example.invalid"],
    ["https://app.example.invalid/api/", "https://app.example.invalid"],
    ["http://localhost:8080", "http://localhost:8080"],
    ["http://127.0.0.1:8080/", "http://127.0.0.1:8080"],
  ])("accepts %s", (url, origin) => {
    expect(loadConfig({ ...env, METRILARK_API_URL: url }).apiOrigin).toBe(origin);
  });

  it.each([
    ["METRILARK_API_URL", "http://app.example.invalid"],
    ["METRILARK_API_URL", "http://localhost.example.invalid"],
    ["METRILARK_API_URL", "https://user:pw@app.example.invalid"],
    ["METRILARK_API_URL", "https://app.example.invalid/other"],
    ["METRILARK_API_URL", "not a url"],
    ["METRILARK_READ_TOKEN", "mlk_sk_secretvalue"],
    ["METRILARK_READ_TOKEN", "mlk_rt_secretvalue\nX: 1"],
    ["METRILARK_ORG", "my-company"],
    ["METRILARK_ORG", undefined],
  ])("refuses %s=%j without repeating the value", (name, value) => {
    let message = "";
    try {
      loadConfig({ ...env, [name]: value });
    } catch (error) {
      message = (error as Error).message;
    }
    expect(message).toContain(`Invalid configuration: ${name}`);
    expect(message).not.toContain("secretvalue");
    expect(message).not.toContain(TOKEN);
  });
});
