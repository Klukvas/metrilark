// Shared parts of the 5-02 k6 scripts. Inputs come from the runner
// (tests/load/run.py) through the environment: PROFILE, PROFILES, SHAPE,
// TARGETS, VU_PLAN, INGEST_URLS, LOGIN_URL and OUT. Nothing here has a default target.
import { SharedArray } from "k6/data";
import http from "k6/http";
import { Counter, Rate } from "k6/metrics";

export const SDK = "browser/0.1.0"; // sdk/browser/src/queue.ts VERSION

export const accepted = new Rate("accepted_requests");
export const unexpected = new Counter("unexpected_status");
export const retryAfterMissing = new Counter("retry_after_missing");
export const refusedIpPrefix = new Counter("refused_ip_prefix");
export const refusedUnavailable = new Counter("refused_unavailable");
export const acceptedEvents = new Counter("accepted_events");

export function required(name) {
  const value = __ENV[name];
  if (!value) throw new Error(`${name} is required (set by tests/load/run.py)`);
  return value;
}

export function loadProfile() {
  const all = JSON.parse(open(required("PROFILES")));
  const name = required("PROFILE");
  const profile = all.profiles[name];
  if (!profile) throw new Error(`unknown profile ${name}`);
  return { name, profile };
}

// VUs per scenario, [preAllocatedVUs, maxVUs], computed by the runner
// (tests/load/generator.py vu_plan) under the generator's memory cap.
function vuPlan() {
  return JSON.parse(required("VU_PLAN"));
}

function executor(name, spec, exec, plan) {
  if (!plan[name]) throw new Error(`VU_PLAN has no scenario ${name}`);
  const [preAllocatedVUs, maxVUs] = plan[name];
  const vus = { preAllocatedVUs, maxVUs };
  const tags = { scenario_kind: spec.kind };
  if (spec.stages) {
    return {
      executor: "ramping-arrival-rate",
      exec,
      startRate: 0,
      timeUnit: "1s",
      tags,
      ...vus,
      stages: spec.stages.map(([seconds, rate]) => ({
        duration: `${seconds}s`,
        target: rate,
      })),
    };
  }
  return {
    executor: "constant-arrival-rate",
    exec,
    rate: spec.rate,
    timeUnit: "1s",
    duration: `${spec.duration_s}s`,
    tags,
    ...vus,
  };
}

// Requests a scenario must start: rate × duration, or the area under its
// stages (tests/load/windows.py scenario_requests computes the same).
export function scenarioRequests(spec) {
  if (!spec.stages) return spec.rate * spec.duration_s;
  let total = 0;
  let previous = 0;
  for (const [seconds, target] of spec.stages) {
    total += ((previous + target) / 2) * seconds;
    previous = target;
  }
  return total;
}

export function options(profile, execs) {
  const scenarios = {};
  const plan = vuPlan();
  // http_reqs always gets samples, so these thresholds never judge an empty metric.
  const thresholds = { ...profile.thresholds };
  for (const [name, spec] of Object.entries(profile.scenarios)) {
    scenarios[name] = executor(name, spec, execs[spec.kind], plan);
    thresholds[`http_reqs{scenario:${name}}`] = [
      `count>=${Math.floor(0.99 * scenarioRequests(spec))}`,
    ];
  }
  return {
    scenarios,
    thresholds,
    insecureSkipTLSVerify: true,
    discardResponseBodies: false,
    summaryTrendStats: ["avg", "p(50)", "p(95)", "p(99)", "max"],
  };
}

// Every threshold metric gets a zero sample in setup(), so no threshold ever
// judges a metric without samples.
export function initCounters() {
  for (const metric of [
    unexpected,
    retryAfterMissing,
    refusedIpPrefix,
    refusedUnavailable,
    acceptedEvents,
  ]) {
    metric.add(0);
  }
}

let sequence = 0;

function randomByte() {
  return Math.floor(Math.random() * 256);
}

// RFC 9562 UUIDv7: 48-bit Unix milliseconds, version 7, variant 10. No
// reliance on a global crypto: uniqueness comes from the VU number and a
// per-VU sequence (bytes 9-14), the rest is Math.random.
export function uuidv7() {
  const bytes = Array.from({ length: 16 }, randomByte);
  let now = Date.now();
  for (let index = 5; index >= 0; index -= 1) {
    bytes[index] = now % 256;
    now = Math.floor(now / 256);
  }
  sequence += 1;
  let unique = sequence;
  for (let index = 14; index >= 11; index -= 1) {
    bytes[index] = unique % 256;
    unique = Math.floor(unique / 256);
  }
  bytes[9] = Math.floor(__VU / 256) % 256;
  bytes[10] = __VU % 256;
  bytes[6] = (bytes[6] & 0x0f) | 0x70;
  bytes[8] = (bytes[8] & 0x3f) | 0x80;
  const hex = Array.from(bytes, (byte) =>
    byte.toString(16).padStart(2, "0"),
  ).join("");
  return `${hex.slice(0, 8)}-${hex.slice(8, 12)}-${hex.slice(12, 16)}-${hex.slice(16, 20)}-${hex.slice(20)}`;
}

// One request per event: a visit's pages, then its custom event. Step `step`
// of a visit; the send order is the shape's (tests/load/traffic.py event_order).
function visitEvent(shape, visit, site, step) {
  const base = {
    pid: site.public_id,
    domain: site.domain,
    prefix: visit.prefix,
    agent: shape.user_agents[visit.user_agent],
  };
  if (step < visit.pages.length) {
    const query =
      step === 0 && visit.utm
        ? `?${Object.entries(visit.utm)
            .map(([k, v]) => `${k}=${v}`)
            .join("&")}`
        : "";
    return {
      ...base,
      name: "pageview",
      path: visit.pages[step] + query,
      referrer: step === 0 ? visit.referrer : null,
    };
  }
  if (step === visit.pages.length && visit.custom) {
    return {
      ...base,
      name: visit.custom[0],
      path: visit.pages[visit.pages.length - 1],
      properties: visit.custom[1],
    };
  }
  throw new Error(
    `shape order names step ${step} of a visit that has no such event`,
  );
}

export function flatten(shape, targets) {
  if (shape.schema !== "metrilark.load.shape.v2")
    throw new Error(
      `shape schema ${shape.schema}: expected metrilark.load.shape.v2`,
    );
  const sites = new Map(targets.sites.map((site) => [site.index, site]));
  return shape.order.map(([number, step]) => {
    const visit = shape.visits[number];
    const site = sites.get(visit.site);
    if (!site) throw new Error(`targets.json has no site ${visit.site}`);
    return visitEvent(shape, visit, site, step);
  });
}

// The shape's events and user agents, built once and shared read-only by every
// VU. k6 runs the init code once per VU: a plain array here made each of the
// hundreds of VUs parse shape.json and hold its own ≈ 15 000 events, which took
// 4.3 GiB at start and grew as k6 added VUs until the Docker VM ran out of memory
// (steady_500, 2026-12-22). An index still names the same event in every VU, so
// the journal can be matched against k6's accepted count.
export function sharedShape(targets) {
  const events = new SharedArray("events", () =>
    flatten(JSON.parse(open(required("SHAPE"))), targets),
  );
  const userAgents = new SharedArray(
    "user_agents",
    () => JSON.parse(open(required("SHAPE"))).user_agents,
  );
  return { events, userAgents };
}

// 198.18.0.0/15 (RFC 2544 benchmark range): prefix p is 198.(18 + p/256).(p%256).0/24.
export function clientAddress(prefix, host) {
  return `198.${18 + Math.floor(prefix / 256)}.${prefix % 256}.${1 + (host % 254)}`;
}

export function ingestBody(item) {
  const event = {
    schema_version: 1,
    event_id: uuidv7(),
    name: item.name,
    occurred_at: new Date().toISOString(),
    url: `https://${item.domain}${item.path}`,
  };
  if (item.referrer) event.referrer = item.referrer;
  if (item.properties) event.properties = item.properties;
  return JSON.stringify({ events: [event] });
}

function scope(response) {
  try {
    return JSON.parse(response.body).scope;
  } catch (_) {
    return undefined;
  }
}

// Records one answer against the allowed statuses of its scenario.
export function judge(response, allowed, tags) {
  const ok = response.status === 202 || response.status === 200;
  accepted.add(ok, tags);
  if (!allowed.includes(response.status))
    unexpected.add(1, { ...tags, status: String(response.status) });
  if ([429, 503].includes(response.status) && !response.headers["Retry-After"])
    retryAfterMissing.add(1, tags);
  if (response.status === 429 && scope(response) === "ip_prefix")
    refusedIpPrefix.add(1, tags);
  // The body says only temporarily_unavailable; the runner reads the cause
  // from ingest_responses_total{status="503",reason}.
  if (response.status === 503) refusedUnavailable.add(1, tags);
  if (response.status === 202) acceptedEvents.add(1, tags);
}

export function postEvent(url, item, host) {
  return http.post(
    `${url}/v1/events?pid=${item.pid}&sdk=${encodeURIComponent(SDK)}`,
    ingestBody(item),
    {
      headers: {
        "Content-Type": "text/plain;charset=UTF-8",
        "User-Agent": item.agent,
        Origin: `https://${item.domain}`,
        "X-Forwarded-For": clientAddress(item.prefix, host),
      },
      // One URL tag per site would make one time series per site and URL.
      tags: { name: "ingest_events" },
      timeout: "30s",
    },
  );
}

export function summary(data, name) {
  const out = required("OUT");
  return {
    [`${out}/summary.json`]: JSON.stringify(data, null, 1),
    stdout: `k6 ${name}: summary in ${out}/summary.json\n`,
  };
}
