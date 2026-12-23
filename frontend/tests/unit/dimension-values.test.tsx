// @vitest-environment jsdom
import { cleanup, render } from "@testing-library/react";
import { afterEach, describe, expect, it } from "vitest";

import { DimensionValueText } from "@/components/reports/dimension-value-text";
import { knownValueLabel, valueText } from "@/lib/reports/dimension-values";

afterEach(cleanup);

describe("knownValueLabel", () => {
  it("names the device types in Russian", () => {
    expect(knownValueLabel("device_type", "desktop")).toBe("Компьютер");
    expect(knownValueLabel("device_type", "mobile")).toBe("Телефон");
    expect(knownValueLabel("device_type", "tablet")).toBe("Планшет");
    expect(knownValueLabel("device_type", "Desktop")).toBe("Компьютер");
  });

  it("an unknown or empty device, browser or system is «Не указано»", () => {
    for (const dimension of ["device_type", "browser", "os"]) {
      expect(knownValueLabel(dimension, "unknown")).toBe("Не указано");
      expect(knownValueLabel(dimension, "")).toBe("Не указано");
    }
  });

  it("leaves everything else as it came: a value of another dimension, or a device nobody named", () => {
    expect(knownValueLabel("device_type", "smart-tv")).toBeNull();
    expect(knownValueLabel("path", "unknown")).toBeNull();
    expect(knownValueLabel("browser", "Firefox")).toBeNull();
    expect(valueText("device_type", "smart-tv")).toBe("smart-tv");
    expect(valueText("device_type", "mobile")).toBe("Телефон");
  });
});

describe("DimensionValueText", () => {
  it("shows a known name as plain text and any other value as safe data text", () => {
    const { container, rerender } = render(<DimensionValueText dimension="device_type" value="tablet" />);
    expect(container.textContent).toBe("Планшет");
    rerender(<DimensionValueText dimension="device_type" value={"ev\u202Eil"} />);
    expect(container.textContent).toContain("‹U+202E›");
  });
});
