export const REVIEW_YEAR = 2026;

export type YearInReview = {
  year: number;
  total_conversations?: number | null;
  replies_sent?: number | null;
  private_notes_sent?: number | null;
  resolved_conversations?: number | null;
  busiest_day?: { date: string; count: number } | null;
  busiest_hour?: number | null;
  avg_first_response_seconds?: number | null;
  csat?: { total: number; average_rating: number; five_star_count: number } | null;
};

export function formatCount(count: number, locale?: string) {
  return new Intl.NumberFormat(locale, count >= 100_000 ? { notation: "compact", maximumFractionDigits: 1 } : {}).format(count);
}

export function peakHour(hour: number, date: string, locale?: string, timeZone?: string) {
  return new Date(`${date}T${String(hour).padStart(2, "0")}:00:00Z`).toLocaleTimeString(locale, { hour: "numeric", timeZone });
}

export function reviewStats(data: YearInReview, locale?: string) {
  const stats: { id: string; label: string; value: string; detail?: string }[] = [];
  const counts = [
    ["conversations", "Conversations handled", data.total_conversations],
    ["replies", "Replies sent", data.replies_sent],
    ["notes", "Private notes", data.private_notes_sent],
    ["resolved", "Conversations resolved", data.resolved_conversations],
  ] as const;
  for (const [id, label, count] of counts) {
    if (count != null && count > 0) stats.push({ id, label, value: formatCount(count, locale) });
  }
  const day = data.busiest_day;
  if (day && day.count > 0) {
    stats.push({ id: "busiest", label: "Busiest day", value: new Date(`${day.date}T12:00:00Z`).toLocaleDateString(locale, { month: "long", day: "numeric", timeZone: "UTC" }), detail: `${formatCount(day.count, locale)} conversations${data.busiest_hour != null ? `, peak at ${peakHour(data.busiest_hour, day.date, locale)}` : ""}` });
  }
  const seconds = data.avg_first_response_seconds;
  if (seconds != null && seconds > 0 && seconds <= 30 * 86400) {
    const [unit, divisor] = ([["day", 86400], ["hour", 3600], ["minute", 60], ["second", 1]] as const).find(([, divisor]) => seconds >= divisor) ?? ["second", 1];
    stats.push({ id: "response", label: "Average first response", value: new Intl.NumberFormat(locale, { style: "unit", unit, unitDisplay: "long" }).format(Math.round(seconds / divisor)) });
  }
  if (data.csat && data.csat.total >= 5 && data.csat.average_rating >= 3.5) {
    stats.push({ id: "csat", label: "Customer satisfaction", value: `${data.csat.average_rating.toLocaleString(locale, { maximumFractionDigits: 1 })} / 5`, detail: `${formatCount(data.csat.five_star_count || data.csat.total, locale)} ${data.csat.five_star_count > 0 ? "five-star ratings" : "ratings"}` });
  }
  return stats;
}

export function storedReview(settings: Record<string, unknown> | undefined, accountId: number) {
  const data = settings?.[`year_in_review_${accountId}_${REVIEW_YEAR}`] as YearInReview | undefined;
  return data?.year === REVIEW_YEAR && reviewStats(data).length > 0 ? data : null;
}

export const reviewPath = (accountId: number) => `/accounts/${accountId}/reports/year-in-review`;
