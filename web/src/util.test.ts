import { describe, expect, it } from "vitest";
import { utcDateLabel } from "./util";

describe("utcDateLabel (C12b analytics x-axis)", () => {
  it("formats a UTC date as 'dd MMM' (en-GB)", () => {
    expect(utcDateLabel("2026-12-08")).toBe("08 Dec");
  });

  it("keeps the calendar date in UTC (no local-zone drift)", () => {
    // 2026-01-01T00:00:00Z must stay 1 Jan even on a host west of UTC.
    expect(utcDateLabel("2026-01-01")).toBe("01 Jan");
    expect(utcDateLabel("2026-11-30")).toBe("30 Nov");
  });

  it("returns '' for an unparseable date", () => {
    expect(utcDateLabel("not-a-date")).toBe("");
  });
});
