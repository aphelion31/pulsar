import { expect, test } from "bun:test";
import { resolveToolSuggestion, reviewScenarioTools } from "./scenarioToolReview";

const instruction = "Ask for the order number. Then hand off to a human.";
const suggestion = {
  tool_id: "handoff",
  tool_title: "Handoff to Human Agent",
  phrase: "hand off to a human",
  replacement: "hand off to a human [@Handoff to Human Agent](tool://handoff)",
};
const suggest = async () => [suggestion];

test("links a missing tool before the first save, then saves the reviewed text", async () => {
  const review = await reviewScenarioTools(instruction, null, suggest);
  expect(review?.instruction).toContain("(tool://handoff)");
  expect(review?.suggestions).toEqual([suggestion]);
  if (!review) throw new Error("expected review");
  expect(await reviewScenarioTools(review.instruction, review, suggest)).toBe(null);
});

test("review survives a form remount and removing the link does not relink it", async () => {
  const review = await reviewScenarioTools(instruction, null, suggest);
  if (!review) throw new Error("expected review");
  const restored = structuredClone(review);
  expect(restored.suggestions).toEqual([suggestion]);
  const removed = resolveToolSuggestion(restored, "handoff", false);
  expect(removed.instruction).toBe(instruction);
  expect(removed.suggestions).toEqual([]);
  expect(await reviewScenarioTools(instruction, removed, suggest)).toBe(null);
});

test("failed tool checks do not block saving", async () => {
  expect(await reviewScenarioTools(instruction, null, async () => { throw new Error("offline"); })).toBe(null);
});
