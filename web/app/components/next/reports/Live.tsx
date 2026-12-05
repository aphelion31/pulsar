// Chatwoot LiveReports.vue + TrafficHeatmaps (Conversation/Resolution + DrilldownDrawer) parity.
import { X } from "lucide-react";
import { useEffect, useMemo, useRef, useState } from "react";
import { Link } from "react-router";
import Avatar from "~/components/next/Avatar";
import { api, type Agent, type Inbox } from "~/lib/api";

type Metrics = Record<string, number>;
type TeamItem = { id: number; name: string };
type HeatmapPoint = { timestamp: number; value: number };
type HeatmapMetric = "conversations_count" | "resolutions_count";

type HeatmapFilters = {
  metric: HeatmapMetric;
  type: "account" | "inbox";
  id?: number;
  groupBy: "hour";
  businessHours: false;
  timezoneOffset: number;
  since: number;
  until: number;
};

type DrilldownRequest = {
  metric: HeatmapMetric;
  label: string;
  filters: HeatmapFilters;
  bucketTimestamp: number;
  bucketValue: number;
};

type DrilldownResponse = {
  meta: {
    total_count: number;
    conversation_count: number;
    record_type: string;
    current_page: number;
    per_page: number;
  };
  payload: Array<{
    record_type: string;
    occurred_at: number | null;
    conversation?: {
      id: number;
      display_id: number;
      contact_name?: string | null;
      inbox_name?: string | null;
      assignee_name?: string | null;
      status: string;
    };
  }>;
};

const RANGE_OPTIONS = [
  { days: 7, label: "Last 7 days" },
  { days: 14, label: "Last 14 days" },
  { days: 30, label: "Last 30 days" },
] as const;

const HOURS = Array.from({ length: 24 }, (_, h) => h);

function buildHeatmapRange(days: number) {
  const now = new Date();
  const end = new Date(now.getFullYear(), now.getMonth(), now.getDate(), 23, 59, 59, 0);
  const start = new Date(now.getFullYear(), now.getMonth(), now.getDate() - (days - 1), 0, 0, 0, 0);
  return {
    since: Math.floor(start.getTime() / 1000),
    until: Math.floor(end.getTime() / 1000),
    startDay: start,
    timezoneOffset: Number((-(now.getTimezoneOffset() / 60)).toFixed(2)),
  };
}

function buildHeatmapDays(startDay: Date, days: number) {
  return Array.from({ length: days }, (_, idx) => {
    const d = new Date(startDay.getFullYear(), startDay.getMonth(), startDay.getDate() + idx, 0, 0, 0, 0);
    return {
      date: d,
      key: `${d.getFullYear()}-${String(d.getMonth() + 1).padStart(2, "0")}-${String(d.getDate()).padStart(2, "0")}`,
      label: d.toLocaleDateString(undefined, { month: "short", day: "numeric" }),
    };
  });
}

function cellToneClass(value: number, maxValue: number, scheme: "blue" | "green"): string {
  if (value <= 0 || maxValue <= 0) return "bg-n-alpha-2 text-n-slate-9 hover:bg-n-alpha-3";
  const ratio = value / maxValue;
  if (scheme === "green") {
    if (ratio >= 0.75) return "bg-n-teal-10 text-white hover:opacity-90";
    if (ratio >= 0.5) return "bg-n-teal-8 text-white hover:opacity-90";
    if (ratio >= 0.25) return "bg-n-teal-5 text-n-slate-12 hover:bg-n-teal-6";
    return "bg-n-teal-3 text-n-slate-12 hover:bg-n-teal-4";
  }
  if (ratio >= 0.75) return "bg-n-blue-10 text-white hover:opacity-90";
  if (ratio >= 0.5) return "bg-n-blue-8 text-white hover:opacity-90";
  if (ratio >= 0.25) return "bg-n-blue-5 text-n-slate-12 hover:bg-n-blue-6";
  return "bg-n-blue-3 text-n-slate-12 hover:bg-n-blue-4";
}

function formatHourWindow(tsSec: number): string {
  const start = new Date(tsSec * 1000);
  const end = new Date((tsSec + 3600) * 1000);
  const day = start.toLocaleDateString(undefined, { weekday: "short", month: "short", day: "numeric" });
  const fmt = (d: Date) => `${String(d.getHours()).padStart(2, "0")}:${String(d.getMinutes()).padStart(2, "0")}`;
  return `${day} · ${fmt(start)} – ${fmt(end)}`;
}

function LivePill() {
  return (
    <span className="inline-flex items-center gap-1.5 rounded-md bg-n-teal-3 px-2 py-0.5 text-xs font-medium text-n-teal-11">
      <span className="size-1.5 rounded-full bg-n-teal-9 animate-pulse" />
      Live
    </span>
  );
}

function TrafficDrilldownDrawer({
  accountId,
  request,
  onClose,
}: {
  accountId: number;
  request: DrilldownRequest | null;
  onClose: () => void;
}) {
  const [page, setPage] = useState(1);
  const [loading, setLoading] = useState(false);
  const [error, setError] = useState("");
  const [data, setData] = useState<DrilldownResponse | null>(null);

  useEffect(() => {
    setPage(1);
  }, [request]);

  useEffect(() => {
    if (!request) return;
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.key === "Escape") onClose();
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, [request, onClose]);

  useEffect(() => {
    if (!request) {
      setData(null);
      setError("");
      setLoading(false);
      return;
    }
    const ctrl = new AbortController();
    setLoading(true);
    setError("");
    const qs = new URLSearchParams({
      metric: request.filters.metric,
      type: request.filters.type,
      group_by: request.filters.groupBy,
      business_hours: "false",
      timezone_offset: String(request.filters.timezoneOffset),
      since: String(request.filters.since),
      until: String(request.filters.until),
      bucket_timestamp: String(request.bucketTimestamp),
      page: String(page),
      per_page: "25",
    });
    if (request.filters.id !== undefined) qs.set("id", String(request.filters.id));

    api<DrilldownResponse>(`/api/v2/accounts/${accountId}/reports/drilldown?${qs.toString()}`, {
      signal: ctrl.signal,
    })
      .then((res) => {
        setData(res);
        setLoading(false);
      })
      .catch((err: unknown) => {
        if (err instanceof DOMException && err.name === "AbortError") return;
        setError(err instanceof Error ? err.message : "Failed to load drill-down records");
        setLoading(false);
      });

    return () => ctrl.abort();
  }, [accountId, request, page]);

  if (!request) return null;

  const totalCount = data?.meta.total_count ?? request.bucketValue;
  const perPage = data?.meta.per_page ?? 25;

  return (
    <div className="fixed inset-0 z-50 flex justify-end bg-black/40" role="dialog" aria-modal="true" aria-label={`${request.label} drill-down`}>
      <div className="flex h-full w-full max-w-lg flex-col bg-n-solid-2 shadow-xl outline outline-1 outline-n-weak">
        <div className="flex items-start justify-between gap-3 border-b border-n-weak px-6 py-4">
          <div>
            <h3 className="text-base font-semibold text-n-slate-12">{request.label}</h3>
            <p className="mt-0.5 text-xs text-n-slate-11">
              {formatHourWindow(request.bucketTimestamp)} · {totalCount} {totalCount === 1 ? "conversation" : "conversations"}
            </p>
          </div>
          <button
            type="button"
            onClick={onClose}
            aria-label="Close drill-down"
            className="rounded-lg p-1.5 text-n-slate-11 hover:bg-n-alpha-2 hover:text-n-slate-12"
          >
            <X className="size-4" />
          </button>
        </div>

        <div className="flex-1 overflow-auto p-6">
          {loading ? (
            <p className="text-sm text-n-slate-11">Loading conversations...</p>
          ) : error ? (
            <p role="alert" className="rounded-lg bg-n-ruby-3 px-3 py-2 text-sm text-n-ruby-11">
              {error}
            </p>
          ) : data && data.payload.length > 0 ? (
            <ul className="divide-y divide-n-weak">
              {data.payload.map((row, idx) => {
                const conv = row.conversation;
                return (
                  <li key={`${conv?.id ?? "conv"}-${idx}`} className="py-3 first:pt-0 last:pb-0">
                    {conv ? (
                      <Link
                        to={`/accounts/${accountId}/conversations/${conv.display_id}`}
                        onClick={onClose}
                        className="block rounded-lg p-2 -mx-2 hover:bg-n-alpha-1"
                      >
                        <div className="flex items-center justify-between gap-2">
                          <span className="text-sm font-medium text-n-brand">
                            #{conv.display_id} · {conv.contact_name || "Unknown contact"}
                          </span>
                          <span className="rounded bg-n-alpha-2 px-1.5 py-0.5 text-[11px] capitalize text-n-slate-11">
                            {conv.status}
                          </span>
                        </div>
                        <div className="mt-1 flex items-center justify-between text-xs text-n-slate-11">
                          <span>{conv.inbox_name || "Inbox"}</span>
                          <span>{row.occurred_at ? new Date(row.occurred_at * 1000).toLocaleTimeString([], { hour: "2-digit", minute: "2-digit" }) : ""}</span>
                        </div>
                      </Link>
                    ) : null}
                  </li>
                );
              })}
            </ul>
          ) : (
            <p className="text-sm text-n-slate-11">No conversations recorded for this hour.</p>
          )}
        </div>

        {data && totalCount > perPage && (
          <div className="flex items-center justify-between border-t border-n-weak px-6 py-3 text-xs text-n-slate-11">
            <button
              type="button"
              disabled={page <= 1 || loading}
              onClick={() => setPage((p) => Math.max(1, p - 1))}
              className="rounded border border-n-weak px-2.5 py-1 disabled:opacity-40"
            >
              Previous
            </button>
            <span>
              Page {page} of {Math.max(1, Math.ceil(totalCount / perPage))}
            </span>
            <button
              type="button"
              disabled={page * perPage >= totalCount || loading}
              onClick={() => setPage((p) => p + 1)}
              className="rounded border border-n-weak px-2.5 py-1 disabled:opacity-40"
            >
              Next
            </button>
          </div>
        )}
      </div>
    </div>
  );
}

function TrafficHeatmapCard({
  accountId,
  title,
  metric,
  colorScheme,
  inboxes,
  isAdmin,
  onOpenDrilldown,
  onResetDrilldown,
}: {
  accountId: number;
  title: string;
  metric: HeatmapMetric;
  colorScheme: "blue" | "green";
  inboxes: Inbox[];
  isAdmin: boolean;
  onOpenDrilldown: (req: DrilldownRequest) => void;
  onResetDrilldown: (metric: HeatmapMetric) => void;
}) {
  const [selectedDays, setSelectedDays] = useState<number>(7);
  const [selectedInbox, setSelectedInbox] = useState<string>("");
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState("");
  const [report, setReport] = useState<{
    points: HeatmapPoint[];
    filters: HeatmapFilters;
    startDay: Date;
    days: number;
  } | null>(null);

  useEffect(() => {
    const ctrl = new AbortController();
    onResetDrilldown(metric);
    setReport(null);
    setLoading(true);
    setError("");

    const { since, until, startDay, timezoneOffset } = buildHeatmapRange(selectedDays);
    const inboxId = selectedInbox ? Number(selectedInbox) : undefined;
    const filters: HeatmapFilters = {
      metric,
      type: inboxId ? "inbox" : "account",
      id: inboxId,
      groupBy: "hour",
      businessHours: false,
      timezoneOffset,
      since,
      until,
    };

    const qs = new URLSearchParams({
      metric,
      type: filters.type,
      group_by: "hour",
      business_hours: "false",
      timezone_offset: String(timezoneOffset),
      since: String(since),
      until: String(until),
    });
    if (inboxId !== undefined) qs.set("id", String(inboxId));

    api<HeatmapPoint[]>(`/api/v2/accounts/${accountId}/reports?${qs.toString()}`, {
      signal: ctrl.signal,
    })
      .then((points) => {
        setReport({
          points: Array.isArray(points) ? points : [],
          filters,
          startDay,
          days: selectedDays,
        });
        setLoading(false);
      })
      .catch((err: unknown) => {
        if (err instanceof DOMException && err.name === "AbortError") return;
        setError(err instanceof Error ? err.message : `Failed to load ${title.toLowerCase()}`);
        setLoading(false);
      });

    return () => ctrl.abort();
  }, [accountId, metric, title, selectedDays, selectedInbox, onResetDrilldown]);

  const { dayRows, pointsMap, maxValue } = useMemo(() => {
    const map = new Map<number, number>();
    let max = 0;
    for (const pt of report?.points ?? []) {
      map.set(pt.timestamp, pt.value);
      if (pt.value > max) max = pt.value;
    }
    const base = report ? { startDay: report.startDay, days: report.days } : buildHeatmapRange(selectedDays);
    return {
      dayRows: buildHeatmapDays(base.startDay, report?.days ?? selectedDays),
      pointsMap: map,
      maxValue: max,
    };
  }, [report, selectedDays]);

  return (
    <section className="rounded-xl bg-n-solid-2 px-6 py-5 shadow-xs outline outline-1 outline-n-weak">
      <div className="mb-4 flex flex-wrap items-center justify-between gap-3">
        <div className="flex items-center gap-2.5">
          <h2 className="text-base font-medium text-n-slate-12">{title}</h2>
          <LivePill />
        </div>
        <div className="flex flex-wrap items-center gap-2">
          <select
            aria-label={`${title} inbox filter`}
            value={selectedInbox}
            onChange={(e) => setSelectedInbox(e.target.value)}
            className="rounded-lg border border-n-weak bg-n-solid-3 px-2.5 py-1.5 text-xs text-n-slate-12 focus:outline-none focus:ring-1 focus:ring-n-brand"
          >
            <option value="">All Inboxes</option>
            {inboxes.map((inbox) => (
              <option key={inbox.id} value={String(inbox.id)}>
                {inbox.name}
              </option>
            ))}
          </select>
          <select
            aria-label={`${title} date range`}
            value={selectedDays}
            onChange={(e) => setSelectedDays(Number(e.target.value))}
            className="rounded-lg border border-n-weak bg-n-solid-3 px-2.5 py-1.5 text-xs text-n-slate-12 focus:outline-none focus:ring-1 focus:ring-n-brand"
          >
            {RANGE_OPTIONS.map((opt) => (
              <option key={opt.days} value={opt.days}>
                {opt.label}
              </option>
            ))}
          </select>
        </div>
      </div>

      {error ? (
        <p role="alert" className="rounded-lg bg-n-ruby-3 px-3 py-2 text-xs text-n-ruby-11">
          {error}
        </p>
      ) : loading && !report ? (
        <p className="py-6 text-sm text-n-slate-11">Loading traffic heatmap...</p>
      ) : (
        <div className="overflow-x-auto">
          <div className="min-w-[680px]">
            <div className="mb-1 grid grid-cols-[64px_repeat(24,minmax(0,1fr))] gap-1 text-center text-[10px] text-n-slate-10">
              <span />
              {HOURS.map((h) => (
                <span key={h}>{String(h).padStart(2, "0")}</span>
              ))}
            </div>
            <div className="space-y-1">
              {dayRows.map((row) => (
                <div key={row.key} className="grid grid-cols-[64px_repeat(24,minmax(0,1fr))] items-center gap-1">
                  <span className="truncate pr-1 text-[11px] text-n-slate-11">{row.label}</span>
                  {HOURS.map((hour) => {
                    const cellStart = Math.floor(
                      new Date(
                        row.date.getFullYear(),
                        row.date.getMonth(),
                        row.date.getDate(),
                        hour,
                        0,
                        0,
                        0,
                      ).getTime() / 1000,
                    );
                    const value = pointsMap.get(cellStart) ?? 0;
                    const cellLabel = `${row.key} ${String(hour).padStart(2, "0")}:00 — ${value}`;
                    return (
                      <button
                        key={hour}
                        type="button"
                        disabled={!isAdmin || !report}
                        title={cellLabel}
                        aria-label={cellLabel}
                        onClick={() => {
                          if (!isAdmin || !report) return;
                          onOpenDrilldown({
                            metric,
                            label: title,
                            filters: report.filters,
                            bucketTimestamp: cellStart,
                            bucketValue: value,
                          });
                        }}
                        className={`h-6 rounded-sm text-[10px] font-medium tabular-nums transition focus:outline-none focus:ring-1 focus:ring-n-brand disabled:cursor-default ${cellToneClass(value, maxValue, colorScheme)}`}
                      >
                        {value > 0 ? value : ""}
                      </button>
                    );
                  })}
                </div>
              ))}
            </div>
          </div>
        </div>
      )}
    </section>
  );
}

export default function Live({ accountId, isAdmin = false }: { accountId: number; isAdmin?: boolean }) {
  const [metrics, setMetrics] = useState<Metrics>({});
  const [agentMetrics, setAgentMetrics] = useState<Metrics[]>([]);
  const [teamMetrics, setTeamMetrics] = useState<Metrics[]>([]);
  const [agents, setAgents] = useState<Agent[]>([]);
  const [teams, setTeams] = useState<TeamItem[]>([]);
  const [inboxes, setInboxes] = useState<Inbox[]>([]);
  const [selectedTeam, setSelectedTeam] = useState<string>("");
  const [error, setError] = useState("");
  const [drilldown, setDrilldown] = useState<DrilldownRequest | null>(null);
  const drilldownOpenRef = useRef(false);

  useEffect(() => {
    drilldownOpenRef.current = drilldown !== null;
  }, [drilldown]);

  const resetDrilldownForMetric = useMemo(
    () => (metric: HeatmapMetric) => {
      setDrilldown((cur) => (cur?.metric === metric ? null : cur));
    },
    [],
  );

  useEffect(() => {
    const v1 = `/api/v1/accounts/${accountId}`;
    Promise.all([
      api<Agent[]>(`${v1}/agents`),
      api<TeamItem[]>(`${v1}/teams`),
      api<{ payload?: Inbox[] } | Inbox[]>(`${v1}/inboxes`),
    ])
      .then(([a, t, i]) => {
        setAgents(Array.isArray(a) ? a : []);
        setTeams(Array.isArray(t) ? t : []);
        const inboxList = Array.isArray(i) ? i : (i?.payload ?? []);
        setInboxes(Array.isArray(inboxList) ? inboxList : []);
      })
      .catch(() => {});
  }, [accountId]);

  useEffect(() => {
    let active = true;
    const base = `/api/v2/accounts/${accountId}/live_reports`;
    const teamQ = selectedTeam ? `?team_id=${selectedTeam}` : "";
    const load = () =>
      Promise.all([
        api<Metrics>(`${base}/conversation_metrics${teamQ}`),
        api<Metrics[]>(`${base}/grouped_conversation_metrics?group_by=assignee_id`),
        api<Metrics[]>(`${base}/grouped_conversation_metrics?group_by=team_id`),
      ])
        .then(([m, a, t]) => {
          if (!active) return;
          setMetrics(m || {});
          setAgentMetrics(Array.isArray(a) ? a : []);
          setTeamMetrics(Array.isArray(t) ? t : []);
          setError("");
        })
        .catch((err: unknown) => {
          if (active) setError(err instanceof Error ? err.message : "Failed to load live reports");
        });
    const poll = () => {
      if (typeof document !== "undefined" && document.hidden) return;
      if (drilldownOpenRef.current) return;
      void load();
    };
    void load();
    const timer = setInterval(poll, 60000);
    return () => {
      active = false;
      clearInterval(timer);
    };
  }, [accountId, selectedTeam]);

  const statusCounts = {
    online: agents.filter((a) => a.availability_status === "online").length,
    busy: agents.filter((a) => a.availability_status === "busy").length,
    offline: agents.filter(
      (a) => a.availability_status !== "online" && a.availability_status !== "busy"
    ).length,
  };

  const agentMap = Object.fromEntries(agents.map((a) => [a.id, a]));
  const teamMap = Object.fromEntries(teams.map((t) => [t.id, t]));

  const metricCards = [
    { key: "open", label: "Open", value: metrics.open ?? 0 },
    { key: "unattended", label: "Unattended", value: metrics.unattended ?? 0 },
    { key: "unassigned", label: "Unassigned", value: metrics.unassigned ?? 0 },
    ...(metrics.pending !== undefined ? [{ key: "pending", label: "Pending", value: metrics.pending }] : []),
  ];

  return (
    <div className="h-full overflow-auto bg-n-background p-6">
      <div className="mx-auto max-w-6xl space-y-5">
        <header className="flex items-center justify-between">
          <h1 className="font-inter-display text-xl font-semibold text-n-slate-12">Overview</h1>
        </header>

        {error && (
          <p role="alert" className="rounded-lg bg-n-ruby-3 px-3 py-2 text-sm text-n-ruby-11">
            {error}
          </p>
        )}

        {/* 65% / 35% Chatwoot top split row */}
        <div className="flex flex-col gap-4 md:flex-row">
          <section className="flex flex-col rounded-xl bg-n-solid-2 px-6 py-5 shadow-xs outline outline-1 outline-n-weak md:w-[65%]">
            <div className="mb-6 flex flex-wrap items-center justify-between gap-2">
              <div className="flex items-center gap-2.5">
                <h2 className="text-base font-medium text-n-slate-12">Open Conversations</h2>
                <LivePill />
              </div>
              {teams.length > 0 && (
                <select
                  aria-label="Filter team"
                  value={selectedTeam}
                  onChange={(e) => setSelectedTeam(e.target.value)}
                  className="rounded-lg border border-n-weak bg-n-solid-3 px-2.5 py-1.5 text-xs text-n-slate-12 focus:outline-none focus:ring-1 focus:ring-n-brand"
                >
                  <option value="">All Teams</option>
                  {teams.map((t) => (
                    <option key={t.id} value={String(t.id)}>
                      {t.name}
                    </option>
                  ))}
                </select>
              )}
            </div>
            <div className="grid flex-1 grid-cols-2 gap-4 sm:grid-cols-3 md:grid-cols-4">
              {metricCards.map((c) => (
                <div key={c.key} className="flex flex-col justify-between gap-1">
                  <span className="text-xs font-medium text-n-slate-11">{c.label}</span>
                  <span className="text-3xl font-medium tabular-nums text-n-slate-12">{c.value}</span>
                </div>
              ))}
            </div>
          </section>

          <section className="flex flex-col rounded-xl bg-n-solid-2 px-6 py-5 shadow-xs outline outline-1 outline-n-weak md:w-[35%]">
            <div className="mb-6 flex items-center gap-2.5">
              <h2 className="text-base font-medium text-n-slate-12">Agent Status</h2>
              <LivePill />
            </div>
            <div className="grid flex-1 grid-cols-3 gap-4">
              <div>
                <div className="text-xs font-medium text-n-slate-11">Online</div>
                <div className="mt-1 text-3xl font-medium tabular-nums text-n-slate-12">
                  {statusCounts.online}
                </div>
              </div>
              <div>
                <div className="text-xs font-medium text-n-slate-11">Busy</div>
                <div className="mt-1 text-3xl font-medium tabular-nums text-n-slate-12">
                  {statusCounts.busy}
                </div>
              </div>
              <div>
                <div className="text-xs font-medium text-n-slate-11">Offline</div>
                <div className="mt-1 text-3xl font-medium tabular-nums text-n-slate-12">
                  {statusCounts.offline}
                </div>
              </div>
            </div>
          </section>
        </div>

        {/* Hourly traffic heatmaps + drilldown drawer (#16953) */}
        <div className="space-y-4">
          <TrafficHeatmapCard
            accountId={accountId}
            title="Conversation Traffic"
            metric="conversations_count"
            colorScheme="blue"
            inboxes={inboxes}
            isAdmin={isAdmin}
            onOpenDrilldown={setDrilldown}
            onResetDrilldown={resetDrilldownForMetric}
          />
          <TrafficHeatmapCard
            accountId={accountId}
            title="Resolutions"
            metric="resolutions_count"
            colorScheme="green"
            inboxes={inboxes}
            isAdmin={isAdmin}
            onOpenDrilldown={setDrilldown}
            onResetDrilldown={resetDrilldownForMetric}
          />
        </div>

        {/* Agent & Team conversation count tables */}
        {[
          { title: "Agent Conversations", rows: agentMetrics, kind: "agent" as const },
          { title: "Team Conversations", rows: teamMetrics, kind: "team" as const },
        ].map((group) => (
          <section
            key={group.title}
            className="rounded-xl bg-n-solid-2 px-6 py-5 shadow-xs outline outline-1 outline-n-weak"
          >
            <div className="mb-4 flex items-center gap-2.5">
              <h2 className="text-base font-medium text-n-slate-12">{group.title}</h2>
              <LivePill />
            </div>
            {group.rows.length === 0 ? (
              <p className="py-6 text-center text-sm text-n-slate-11">
                No active {group.kind} conversations right now.
              </p>
            ) : (
              <div className="overflow-x-auto">
                <table className="w-full text-left text-sm">
                  <thead>
                    <tr className="border-b border-n-weak text-xs font-medium text-n-slate-11">
                      <th className="py-2.5 pr-4">{group.kind === "agent" ? "Agent" : "Team"}</th>
                      <th className="py-2.5 px-4 text-right">Open</th>
                      <th className="py-2.5 px-4 text-right">Unattended</th>
                      <th className="py-2.5 pl-4 text-right">Unassigned</th>
                    </tr>
                  </thead>
                  <tbody className="divide-y divide-n-weak">
                    {group.rows.map((row, idx) => {
                      const rowId = row.assignee_id ?? row.team_id ?? idx;
                      const ag = group.kind === "agent" ? agentMap[rowId] : undefined;
                      const label =
                        group.kind === "agent"
                          ? ag?.name ?? `Agent #${rowId}`
                          : teamMap[rowId]?.name ?? `Team #${rowId}`;
                      return (
                        <tr key={rowId} className="hover:bg-n-alpha-1">
                          <td className="py-3 pr-4">
                            <div className="flex items-center gap-2.5">
                              {group.kind === "agent" && (
                                <Avatar
                                  size={28}
                                  name={label}
                                  src={ag?.thumbnail}
                                  status={
                                    ag?.availability_status === "online"
                                      ? "online"
                                      : ag?.availability_status === "busy"
                                        ? "busy"
                                        : "offline"
                                  }
                                />
                              )}
                              <span className="font-medium text-n-slate-12">{label}</span>
                            </div>
                          </td>
                          <td className="py-3 px-4 text-right font-mono tabular-nums text-n-slate-12">
                            {row.open ?? 0}
                          </td>
                          <td className="py-3 px-4 text-right font-mono tabular-nums text-n-slate-11">
                            {row.unattended ?? 0}
                          </td>
                          <td className="py-3 pl-4 text-right font-mono tabular-nums text-n-slate-11">
                            {row.unassigned ?? 0}
                          </td>
                        </tr>
                      );
                    })}
                  </tbody>
                </table>
              </div>
            )}
          </section>
        ))}
      </div>

      <TrafficDrilldownDrawer
        accountId={accountId}
        request={drilldown}
        onClose={() => setDrilldown(null)}
      />
    </div>
  );
}
