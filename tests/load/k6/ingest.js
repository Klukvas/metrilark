// Ingest profiles of 5-02 (baseline_40, steady_500, above_ceiling, abuse_5000,
// worker_replay): browser-SDK requests to the stand's ingest instances.
// Run only through tests/load/run.py, which sets every input.
import exec from "k6/execution";
import {
  initCounters,
  judge,
  loadProfile,
  options as profileOptions,
  postEvent,
  required,
  sharedShape,
  summary,
} from "./lib.js";

const { name, profile } = loadProfile();
const TARGETS = JSON.parse(open(required("TARGETS")));
const { events: EVENTS, userAgents: USER_AGENTS } = sharedShape(TARGETS);
const INGEST = required("INGEST_URLS").split(",");
// Abuse comes from the last four /24 of the benchmark range; the shape never uses them.
const ABUSE_PREFIXES = [508, 509, 510, 511];

export const options = profileOptions(profile, {
  events: "events",
  abuse: "abuse",
});

export function setup() {
  initCounters();
}

function pick(list, index) {
  return list[index % list.length];
}

export function events() {
  const index = exec.scenario.iterationInTest;
  const item = EVENTS[index % EVENTS.length];
  const response = postEvent(pick(INGEST, index), item, index);
  judge(response, profile.allowed_status.events, { kind: "events" });
}

// Half valid requests against one trial project, half a PublicId with a
// broken checksum (401 before any lookup): a flood against one tenant.
export function abuse() {
  const index = exec.scenario.iterationInTest;
  const valid = TARGETS.abuse_public_id;
  const broken = valid.slice(0, -1) + (valid.endsWith("a") ? "b" : "a");
  const item = {
    pid: index % 2 === 0 ? valid : broken,
    domain: TARGETS.abuse_domain,
    prefix: pick(ABUSE_PREFIXES, index),
    agent: pick(USER_AGENTS, index),
    name: "pageview",
    path: "/",
  };
  const response = postEvent(pick(INGEST, index), item, index);
  judge(response, profile.allowed_status.abuse, { kind: "abuse" });
}

export function handleSummary(data) {
  return summary(data, name);
}
