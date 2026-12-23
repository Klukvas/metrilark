import { z } from "zod";

// Configure before constructing ANY schema, in both server and client graphs.
// A caught JIT capability probe still emits a strict-CSP violation in browsers.
z.config({ jitless: true });

export { z };
