import { describe, expect, it } from "vitest";

import { hostilePropertyDimensions } from "../../e2e-shared/hostile-dimensions";

describe("hostilePropertyDimensions", () => {
  it("passes ordinary property keys (the stand's false positive of 4-10 Н-5)", () => {
    const answer = {
      items: [
        {
          dimension: "path",
          filterable: true,
          funnel_filterable: true,
          scope: "event",
        },
        {
          dimension: "prop:s9_mzjonsfbxl",
          filterable: true,
          funnel_filterable: true,
          scope: "event",
        },
        {
          dimension: "prop:s9_osqvauvrmv",
          filterable: true,
          funnel_filterable: true,
          scope: "event",
        },
      ],
    };
    expect(hostilePropertyDimensions(answer)).toEqual([]);
  });

  it("names keys with a raw angle bracket or quote", () => {
    const answer = {
      items: [
        { dimension: "prop:<img>" },
        { dimension: 'prop:a"b' },
        { dimension: "prop:ok" },
        { dimension: "path" },
      ],
    };
    expect(hostilePropertyDimensions(answer)).toEqual([
      "prop:<img>",
      'prop:a"b',
    ]);
  });

  it.each(["prop:a<b", "prop:a>b", 'prop:a"b'])(
    "names a key with one hostile character: %s",
    (dimension) => {
      expect(
        hostilePropertyDimensions({
          items: [{ dimension }, { dimension: "prop:plain" }],
        }),
      ).toEqual([dimension]);
    },
  );

  it("refuses an answer without items", () => {
    expect(() => hostilePropertyDimensions({ code: "not_found" })).toThrow(
      "without items",
    );
  });
});
