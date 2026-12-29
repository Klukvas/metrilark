#!/usr/bin/env node
/** stdio entry point. stdout carries the protocol; diagnostics go to stderr. */
import { serveStdio } from "@modelcontextprotocol/server/stdio";
import { loadConfig } from "./config.js";
import { redactor, serverFactory } from "./server.js";

try {
  const config = loadConfig(process.env);
  const redact = redactor(config);
  serveStdio(serverFactory(config), {
    onerror: (error) => {
      process.stderr.write(`metrilark-mcp: ${redact(error.message)}\n`);
    },
  });
} catch (error) {
  process.stderr.write(
    `metrilark-mcp: ${error instanceof Error ? error.message : "failed to start"}\n`,
  );
  process.exitCode = 1;
}
