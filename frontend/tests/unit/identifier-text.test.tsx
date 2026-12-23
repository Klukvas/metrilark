// @vitest-environment jsdom
import { cleanup, render } from "@testing-library/react";
import { afterEach, describe, expect, it } from "vitest";

import { IdentifierText } from "@/components/data/identifier-text";

import { HOSTILE_STRINGS } from "../../e2e-shared/hostile-strings";

/** An event name wraps only after «_», «.» or «:» (QA 4-02); anything else stays `DataText`. */

afterEach(cleanup);

describe("IdentifierText", () => {
  it("offers a break only after «_», «.» and «:» and keeps the text whole", () => {
    const { container } = render(<IdentifierText value="legacy_click.v2:done" />);
    const name = container.querySelector("bdi");
    expect(name?.textContent).toBe("legacy_click.v2:done");
    expect(name?.innerHTML).toBe("legacy_<wbr>click.<wbr>v2:<wbr>done");
    expect(name?.className).toBe("[overflow-wrap:normal]");
  });

  it("a string that is no identifier is shown by DataText, hidden characters marked", () => {
    for (const hostile of HOSTILE_STRINGS) {
      const { container } = render(<IdentifierText value={hostile.value} />);
      expect(container.textContent).toBe(hostile.visible);
      expect(container.querySelector("wbr")).toBeNull();
      cleanup();
    }
  });
});
