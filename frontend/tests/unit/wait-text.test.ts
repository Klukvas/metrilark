import { describe, expect, it } from "vitest";

import { waitText } from "@/lib/actions/wait-text";

/** A cooldown in seconds under a minute, then minutes, then hours and minutes (QA 4-05 m7). */

describe("waitText", () => {
  it.each([
    [1, "1 с"], [59, "59 с"], [60, "1 мин"], [61, "2 мин"], [120, "2 мин"], [1260, "21 мин"], [1800, "30 мин"],
    [3599, "1 ч 00 мин"], [3600, "1 ч 00 мин"], [3660, "1 ч 01 мин"], [86_400, "24 ч 00 мин"],
  ])("%i s → «%s»", (seconds, text) => {
    expect(waitText(seconds)).toBe(text);
  });
});
