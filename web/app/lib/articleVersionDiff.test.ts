import { describe, expect, test } from "bun:test";
import { computeLineDiff } from "./articleVersionDiff";

describe("articleVersionDiff (#17015, #17076)", () => {
  test("marks all lines as added when there is no previous version", () => {
    const diff = computeLineDiff("", "Line 1\nLine 2");
    expect(diff).toEqual([
      { type: "added", text: "Line 1" },
      { type: "added", text: "Line 2" },
    ]);
  });

  test("shows removed old lines and added new lines against previous version", () => {
    const diff = computeLineDiff(
      "Returns within 30 days\nUnchanged line",
      "Returns within 14 days\nUnchanged line"
    );
    expect(diff).toEqual([
      { type: "removed", text: "Returns within 30 days" },
      { type: "added", text: "Returns within 14 days" },
      { type: "same", text: "Unchanged line" },
    ]);
  });
});
