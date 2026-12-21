import { expect, test } from "bun:test";
import { formatCount, peakHour, reviewStats, storedReview } from "./yearInReview";

test("Wrapped uses only activity in the active account's stored 2026 review", () => {
  const settings = { year_in_review_1_2026: { year: 2026, replies_sent: 0 }, year_in_review_2_2026: { year: 2026, private_notes_sent: 3 } };
  expect(storedReview(settings, 1)).toBe(null);
  expect(storedReview(settings, 2)).toEqual(settings.year_in_review_2_2026);
  expect(storedReview(settings, 3)).toBe(null);
});

test("Wrapped gates CSAT and first response at inclusive thresholds and keeps separate stats", () => {
  expect(reviewStats({ year: 2026, avg_first_response_seconds: 0, csat: { total: 4, average_rating: 5, five_star_count: 4 } })).toEqual([]);
  expect(reviewStats({ year: 2026, avg_first_response_seconds: 30 * 86400 + 1, csat: { total: 5, average_rating: 3.4, five_star_count: 1 } })).toEqual([]);
  expect(reviewStats({ year: 2026, replies_sent: 3, private_notes_sent: 2, resolved_conversations: 1, avg_first_response_seconds: 30 * 86400, csat: { total: 5, average_rating: 3.5, five_star_count: 1 } }, "en-US").map((item) => item.id)).toEqual(["replies", "notes", "resolved", "response", "csat"]);
});

test("Wrapped formats large counts and a midnight UTC peak in the viewer's time zone", () => {
  expect(formatCount(99_999, "en-US")).toBe("99,999");
  expect(formatCount(306_300, "en-US")).toBe("306.3K");
  expect(peakHour(0, "2026-06-01", "en-US", "Asia/Bangkok")).toBe("7 AM");
});
