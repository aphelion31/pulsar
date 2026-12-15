export type DiffLine = {
  type: "same" | "removed" | "added";
  text: string;
};

/**
 * Computes a line-level LCS diff between `fromText` and `toText`
 * for Help Center article version comparison (#17015 / #17076).
 */
export function computeLineDiff(fromText: string, toText: string): DiffLine[] {
  const fromLines = fromText ? fromText.split("\n") : [];
  const toLines = toText ? toText.split("\n") : [];
  const m = fromLines.length;
  const n = toLines.length;
  if (m === 0 && n === 0) return [];

  const dp: number[][] = Array.from({ length: m + 1 }, () =>
    Array<number>(n + 1).fill(0)
  );
  for (let i = m - 1; i >= 0; i--) {
    for (let j = n - 1; j >= 0; j--) {
      if (fromLines[i] === toLines[j]) {
        dp[i]![j] = 1 + dp[i + 1]![j + 1]!;
      } else {
        dp[i]![j] = Math.max(dp[i + 1]![j]!, dp[i]![j + 1]!);
      }
    }
  }

  const out: DiffLine[] = [];
  let i = 0;
  let j = 0;
  while (i < m && j < n) {
    if (fromLines[i] === toLines[j]) {
      out.push({ type: "same", text: fromLines[i]! });
      i++;
      j++;
    } else if (dp[i + 1]![j]! >= dp[i]![j + 1]!) {
      out.push({ type: "removed", text: fromLines[i]! });
      i++;
    } else {
      out.push({ type: "added", text: toLines[j]! });
      j++;
    }
  }
  while (i < m) {
    out.push({ type: "removed", text: fromLines[i]! });
    i++;
  }
  while (j < n) {
    out.push({ type: "added", text: toLines[j]! });
    j++;
  }
  return out;
}
