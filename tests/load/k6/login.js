// login_abuse_1000 of 5-02 (ADR-0003): wrong-password logins for synthetic
// addresses, with a 40 EPS ingest background whose p95 must not degrade.
// Requests go straight to the API, which trusts X-Forwarded-For from
// 127.0.0.1 only, so the synthetic client prefixes reach its per-prefix
// limiter (through Caddy every login would share one address and the
// limiter would answer almost all of them without Argon2).
// Run only through tests/load/run.py.
import exec from "k6/execution";
import http from "k6/http";
import {
  clientAddress,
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
const { events: EVENTS } = sharedShape(TARGETS);
const INGEST = required("INGEST_URLS").split(",");
const LOGIN_URL = required("LOGIN_URL");
// The dashboard origin the API expects in Origin (AUTH__ORIGIN).
const LOGIN_ORIGIN = required("LOGIN_ORIGIN");
// Addresses under the reserved .test TLD: no such accounts exist on the stand.
const ACCOUNTS = 500;
// Prefixes 0..507 of 198.18.0.0/15, as the event profiles use.
const PREFIXES = 508;

export const options = profileOptions(profile, {
  events: "events",
  login: "login",
});

export function setup() {
  initCounters();
}

export function events() {
  const index = exec.scenario.iterationInTest;
  const item = EVENTS[index % EVENTS.length];
  const response = postEvent(INGEST[index % INGEST.length], item, index);
  judge(response, profile.allowed_status.events, { kind: "events" });
}

export function login() {
  const index = exec.scenario.iterationInTest;
  const body = JSON.stringify({
    email: `load-${index % ACCOUNTS}@login.example.test`,
    password: `wrong-${index}`,
  });
  const response = http.post(LOGIN_URL, body, {
    headers: {
      "Content-Type": "application/json",
      Accept: "application/json",
      Origin: LOGIN_ORIGIN,
      "X-Forwarded-For": clientAddress(index % PREFIXES, index),
    },
    tags: { name: "login" },
    timeout: "30s",
  });
  judge(response, profile.allowed_status.login, { kind: "login" });
}

export function handleSummary(data) {
  return summary(data, name);
}
