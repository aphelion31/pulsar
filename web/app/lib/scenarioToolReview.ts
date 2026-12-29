export type ToolSuggestion = {
  tool_id: string;
  tool_title: string;
  phrase: string;
  replacement: string;
};

export type ToolReview = { instruction: string; suggestions: ToolSuggestion[] };

export async function reviewScenarioTools(
  instruction: string,
  reviewed: ToolReview | null,
  suggest: () => Promise<ToolSuggestion[]>,
): Promise<ToolReview | null> {
  if (reviewed?.instruction === instruction) return null;
  try {
    const linked: ToolSuggestion[] = [];
    for (const suggestion of await suggest()) {
      const { phrase, replacement } = suggestion;
      if (!phrase) continue;
      const segments = instruction.split(/(\[[^\]]+\]\(tool:\/\/[^)]+\))/);
      const index = segments.findIndex((segment, i) => i % 2 === 0 && segment.includes(phrase));
      if (index < 0) continue;
      segments[index] = segments[index].replace(phrase, () => replacement);
      instruction = segments.join("");
      linked.push(suggestion);
    }
    return linked.length ? { instruction, suggestions: linked } : null;
  } catch {
    // A failed check must not prevent saving.
    return null;
  }
}

export function resolveToolSuggestion(review: ToolReview, toolId: string, keep: boolean): ToolReview {
  const suggestion = review.suggestions.find((item) => item.tool_id === toolId);
  return {
    instruction: !keep && suggestion
      ? review.instruction.replace(suggestion.replacement, () => suggestion.phrase)
      : review.instruction,
    suggestions: review.suggestions.filter((item) => item.tool_id !== toolId),
  };
}
