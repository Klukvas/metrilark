import { describe, expect, it } from "vitest";

import { resolvePeriod, shiftDate, todayIn } from "@/lib/url/period";
import { ApiError } from "@/lib/api/errors";
import { parseGoalId } from "@/lib/url/ids";
import {
  carryOverToProject,
  dropUnknownGoal,
  DEFAULT_REPORT_STATE,
  isCanonical,
  MAX_FILTERS,
  MAX_SEARCH_BYTES,
  parseDimension,
  parseReportState,
  parseSearch,
  parseStack,
  screenQuery,
  periodDays,
  serializeReportState,
} from "@/lib/url/report-state";

const params = (query: string) => new URLSearchParams(query);

describe("parseReportState", () => {
  it("returns defaults for an empty query", () => {
    expect(parseReportState(params(""))).toEqual(DEFAULT_REPORT_STATE);
  });

  it("reads every field of a canonical URL", () => {
    const state = parseReportState(
      params("env=staging&from=2026-11-01&to=2026-11-07&compare=previous_period&filter=path:is:/pricing"),
    );
    expect(state).toEqual({
      environment: "staging",
      period: { kind: "custom", from: "2026-11-01", to: "2026-11-07" },
      compare: "previous_period",
      metric: "pageviews",
      interval: "day",
      goal: null,
      filters: ["path:is:/pricing"],
    });
  });

  it("falls back to defaults for unknown or invalid values", () => {
    const state = parseReportState(params("env=prod&period=2y&compare=yes&from=2026-02-30&to=2026-03-01"));
    expect(state).toEqual(DEFAULT_REPORT_STATE);
  });

  it("ignores a reversed custom range", () => {
    expect(parseReportState(params("from=2026-11-07&to=2026-11-01")).period).toEqual({ kind: "preset", preset: "7d" });
  });

  it("keeps only filters that match the contract syntax", () => {
    const state = parseReportState(
      params(
        "filter=path:is:/a&filter=prop:plan:is:pro&filter=email:is:x&filter=path:regex:.*&filter=prop:Bad:is:x&filter=path:is:",
      ),
    );
    expect(state.filters).toEqual(["path:is:/a", "prop:plan:is:pro"]);
  });

  it("allows colons inside the value and rejects values over 512 bytes", () => {
    const long = "ж".repeat(257); // 514 bytes in UTF-8
    const state = parseReportState(params(`filter=${encodeURIComponent("path:is:/a:b")}&filter=path:is:${long}`));
    expect(state.filters).toEqual(["path:is:/a:b"]);
  });

  it("drops duplicates and caps the number of filters", () => {
    const query = Array.from({ length: MAX_FILTERS + 3 }, (_, index) => `filter=path:is:/p${index}`).join("&");
    const state = parseReportState(params(`${query}&filter=path:is:/p0`));
    expect(state.filters).toHaveLength(MAX_FILTERS);
    expect(new Set(state.filters).size).toBe(MAX_FILTERS);
  });
});

describe("filter order", () => {
  it("gives the same state and URL whatever order the filters come in", () => {
    const first = parseReportState(params("filter=path:is:/b&filter=browser:is:Firefox"));
    const second = parseReportState(params("filter=browser:is:Firefox&filter=path:is:/b"));
    expect(first).toEqual(second);
    expect(serializeReportState(first).toString()).toBe(serializeReportState(second).toString());
  });
});

describe("serializeReportState", () => {
  it("omits defaults so equal states give equal URLs", () => {
    expect(serializeReportState(DEFAULT_REPORT_STATE).toString()).toBe("");
  });

  it("round-trips through parse", () => {
    const query = "env=staging&period=31d&compare=previous_period&filter=path%3Ais%3A%2Fa";
    expect(serializeReportState(parseReportState(params(query))).toString()).toBe(query);
  });

  it("reports non-canonical URLs", () => {
    expect(isCanonical(params("compare=previous_period&env=staging"))).toBe(false);
    expect(isCanonical(params("env=staging&compare=previous_period"))).toBe(true);
    expect(isCanonical(params("env=production"))).toBe(false);
  });
});

describe("carryOverToProject", () => {
  it("keeps period and environment but drops property filters", () => {
    const state = parseReportState(params("env=staging&period=31d&filter=prop:plan:is:pro&filter=path:is:/a"));
    const { state: carried, droppedFilters } = carryOverToProject(state);
    expect(carried).toEqual({ ...state, filters: ["path:is:/a"] });
    expect(droppedFilters).toEqual(["prop:plan:is:pro"]);
  });
});

describe("resolvePeriod", () => {
  const now = new Date("2026-11-11T23:30:00Z");

  it("counts presets back from today in the report timezone", () => {
    // 23:30 UTC is already 12 November in Kyiv.
    expect(todayIn("Europe/Kyiv", now)).toBe("2026-11-12");
    expect(resolvePeriod({ kind: "preset", preset: "7d" }, "Europe/Kyiv", now)).toEqual({
      from: "2026-11-06",
      to: "2026-11-12",
    });
    expect(resolvePeriod({ kind: "preset", preset: "today" }, "America/New_York", now)).toEqual({
      from: "2026-11-11",
      to: "2026-11-11",
    });
  });

  it("returns a custom range unchanged", () => {
    expect(resolvePeriod({ kind: "custom", from: "2026-01-01", to: "2026-01-31" }, "Etc/UTC", now)).toEqual({
      from: "2026-01-01",
      to: "2026-01-31",
    });
  });

  it("shifts dates across month and year boundaries", () => {
    expect(shiftDate("2026-03-01", -1)).toBe("2026-02-28");
    expect(shiftDate("2026-01-01", -364)).toBe("2025-01-02");
  });
});

const GOAL = "goal_01j3tw4000e008000000001g01";

describe("metric, interval and goal (S5)", () => {
  it("reads them and writes them after compare, before filters", () => {
    const query = `env=staging&period=31d&compare=previous_period&metric=conversion_rate&interval=week&goal=${GOAL}&filter=path%3Ais%3A%2Fa`;
    const state = parseReportState(params(query));
    expect(state).toMatchObject({ metric: "conversion_rate", interval: "week", goal: GOAL });
    expect(serializeReportState(state).toString()).toBe(query);
    expect(isCanonical(params(query))).toBe(true);
  });

  it("falls back to the defaults for unknown values", () => {
    const state = parseReportState(params("metric=revenue&interval=minute&goal=goal_bad"));
    expect(state).toEqual(DEFAULT_REPORT_STATE);
    expect(isCanonical(params("metric=pageviews&interval=day"))).toBe(false);
  });

  it("a goal metric without a goal falls back to pageviews", () => {
    expect(parseReportState(params("metric=goal_events")).metric).toBe("pageviews");
    expect(parseReportState(params(`metric=goal_events&goal=${GOAL}`)).metric).toBe("goal_events");
  });

  it("drops interval=hour for a period over 31 days and keeps it up to 31", () => {
    expect(parseReportState(params("period=31d&interval=hour")).interval).toBe("hour");
    expect(parseReportState(params("from=2026-10-01&to=2026-10-31&interval=hour")).interval).toBe("hour");
    expect(parseReportState(params("from=2026-10-01&to=2026-11-01&interval=hour")).interval).toBe("day");
    expect(parseReportState(params("period=90d&interval=hour")).interval).toBe("day");
    expect(parseReportState(params("period=12mo&interval=hour")).interval).toBe("day");
  });

  it("counts period days with both ends included", () => {
    expect(periodDays({ kind: "preset", preset: "today" })).toBe(1);
    expect(periodDays({ kind: "preset", preset: "31d" })).toBe(31);
    expect(periodDays({ kind: "custom", from: "2026-03-01", to: "2026-03-31" })).toBe(31);
  });
});

describe("default period of a screen (D1)", () => {
  it("an old period=30d link opens the screen's default period", () => {
    expect(parseReportState(params("period=30d")).period).toEqual({ kind: "preset", preset: "7d" });
    expect(parseReportState(params("period=30d"), { defaultPeriod: "31d" }).period).toEqual({ kind: "preset", preset: "31d" });
    expect(isCanonical(params("period=30d"))).toBe(false);
  });

  it("omits the screen's own default and writes any other preset", () => {
    const options = { defaultPeriod: "31d" } as const;
    expect(parseReportState(params(""), options).period).toEqual({ kind: "preset", preset: "31d" });
    expect(serializeReportState(parseReportState(params(""), options), options).toString()).toBe("");
    expect(serializeReportState(parseReportState(params("period=7d"), options), options).toString()).toBe("period=7d");
    expect(isCanonical(params("period=31d"), options)).toBe(false);
  });

  it("keeps every URL of the earlier state byte for byte", () => {
    const earlier = [
      "",
      "env=staging",
      "period=today",
      "period=90d",
      "period=12mo",
      "from=2026-11-01&to=2026-11-07",
      "compare=previous_period",
      "filter=path%3Ais%3A%2Fpricing",
      "env=staging&from=2026-11-01&to=2026-11-07&compare=previous_period&filter=browser%3Ais%3AFirefox&filter=prop%3Aplan%3Ais%3Apro",
    ];
    for (const query of earlier) {
      expect(isCanonical(params(query))).toBe(true);
      expect(serializeReportState(parseReportState(params(query))).toString()).toBe(query);
    }
  });
});

describe("carryOverToProject and the goal", () => {
  it("drops the goal and a goal metric, keeps metric and interval otherwise", () => {
    const withGoal = parseReportState(params(`metric=conversion_rate&goal=${GOAL}&interval=week`));
    expect(carryOverToProject(withGoal).state).toEqual({ ...withGoal, metric: "pageviews", goal: null });
    const plain = parseReportState(params("metric=visitors&interval=week"));
    expect(carryOverToProject(plain).state).toEqual(plain);
  });
});

describe("resolvePeriod of the 31-day preset", () => {
  it("covers 31 days ending today", () => {
    expect(resolvePeriod({ kind: "preset", preset: "31d" }, "Etc/UTC", new Date("2026-11-11T12:00:00Z"))).toEqual({ from: "2026-10-12", to: "2026-11-11" });
  });
});

describe("the dimension of a detailed report", () => {
  it("accepts the API dimensions, properties included, and nothing else", () => {
    for (const dimension of ["path", "referrer_source", "device_type", "prop:plan", "prop:a1_b"]) expect(parseDimension(dimension)).toBe(dimension);
    for (const raw of ["country", "prop:", "prop:Plan", "prop:1a", "path:is", "PATH", "", "prop:plan/x"]) expect(parseDimension(raw)).toBeNull();
  });
});

describe("search of a detailed report (D16)", () => {
  const detail = { defaultPeriod: "31d", hasSearch: true } as const;

  it("is read within 1–512 bytes; a longer one is dropped", () => {
    expect(parseSearch(params("search=chrome"))).toBe("chrome");
    expect(parseSearch(params(""))).toBe("");
    expect(parseSearch(params(`search=${"я".repeat(MAX_SEARCH_BYTES / 2)}`))).toBe("я".repeat(MAX_SEARCH_BYTES / 2));
    expect(parseSearch(params(`search=${"я".repeat(MAX_SEARCH_BYTES / 2 + 1)}`))).toBe("");
  });

  it("stays after the report context on a screen that keeps it, and is not canonical anywhere else", () => {
    expect(isCanonical(params("filter=browser%3Ais%3AChrome&search=mob"), detail)).toBe(true);
    expect(isCanonical(params("search=mob&filter=browser%3Ais%3AChrome"), detail)).toBe(false);
    expect(isCanonical(params("search="), detail)).toBe(false);
    expect(isCanonical(params("search=mob"))).toBe(false);
    expect(screenQuery(DEFAULT_REPORT_STATE, "mob", detail).toString()).toBe("period=7d&search=mob");
    expect(screenQuery(DEFAULT_REPORT_STATE, "mob").toString()).toBe("");
  });
});

describe("stack of the connection instruction (4-03 R9)", () => {
  const connection = { hasStack: true } as const;

  it("reads js, nextjs and server; anything else is the default js", () => {
    expect(parseStack(params("stack=nextjs"))).toBe("nextjs");
    expect(parseStack(params("stack=server"))).toBe("server");
    for (const query of ["", "stack=", "stack=python", "stack=JS", "stack=js"]) expect(parseStack(params(query))).toBe("js");
  });

  it("stays after the report context only on the screen that keeps it, the default left out", () => {
    expect(screenQuery({ ...DEFAULT_REPORT_STATE, environment: "staging" }, "", connection, "server").toString()).toBe("env=staging&stack=server");
    expect(screenQuery(DEFAULT_REPORT_STATE, "", connection, "js").toString()).toBe("");
    expect(screenQuery(DEFAULT_REPORT_STATE, "", {}, "server").toString()).toBe("");
    expect(isCanonical(params("env=staging&stack=nextjs"), connection)).toBe(true);
    expect(isCanonical(params("stack=nextjs&env=staging"), connection)).toBe(false);
    expect(isCanonical(params("stack=js"), connection)).toBe(false);
    expect(isCanonical(params("stack=python"), connection)).toBe(false);
  });

  it("is not carried to other screens and leaves their URLs as they were", () => {
    expect(isCanonical(params("stack=server"))).toBe(false);
    expect(isCanonical(params("filter=browser%3Ais%3AChrome&search=mob&stack=server"), { hasSearch: true })).toBe(false);
    expect(screenQuery(DEFAULT_REPORT_STATE, "mob", { hasSearch: true }).toString()).toBe("search=mob");
    expect(isCanonical(params("env=staging&compare=previous_period"), connection)).toBe(true);
  });
});

describe("dropUnknownGoal", () => {
  const goal = parseGoalId("goal_01j3tw4000e008000000000063");
  const withGoal = { ...DEFAULT_REPORT_STATE, goal, metric: "conversion_rate" as const, filters: ["path:is:/pricing"] };
  const notFound = new ApiError(404, "not_found", "Цель не найдена.");

  it("a 404 of a report with a goal drops the goal and its metric, keeping the rest", () => {
    expect(dropUnknownGoal(withGoal, notFound)).toEqual({ ...withGoal, goal: null, metric: DEFAULT_REPORT_STATE.metric });
  });

  it("keeps a metric that does not need a goal", () => {
    expect(dropUnknownGoal({ ...withGoal, metric: "visitors" }, notFound)).toMatchObject({ goal: null, metric: "visitors" });
  });

  it.each([
    ["no goal in the URL", { ...withGoal, goal: null }, notFound],
    ["another error", withGoal, new ApiError(503, "temporarily_unavailable", "x")],
    ["another 404 code", withGoal, new ApiError(404, "unknown", "x")],
    ["not an API error", withGoal, new Error("network")],
  ] as const)("returns null for %s", (_name, state, error) => {
    expect(dropUnknownGoal(state, error)).toBeNull();
  });
});
