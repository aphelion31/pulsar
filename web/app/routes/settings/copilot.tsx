import { useEffect, useState } from "react";
import { Link, useNavigate, useOutletContext, useParams } from "react-router";
import Button from "~/components/next/Button";
import { acct, api } from "~/lib/api";
import type { ShellCtx } from "../shell";

type CopilotSettings = {
  show_on_home?: boolean | null;
  assistant_id?: number | null;
};

type AccountPayload = {
  id: number;
  name: string;
  settings?: {
    copilot?: CopilotSettings | null;
  };
};

type AssistantItem = {
  id: number;
  name: string;
  description?: string | null;
  approved_responses_count?: number;
  inbox_ids?: number[];
};

type CustomTool = {
  id: number;
  title: string;
  slug: string;
  http_method: string;
  endpoint_url: string;
  enabled: boolean;
};

type McpServer = {
  id: number;
  name: string;
  url: string;
  status: string;
  enabled: boolean;
};

const selectCls =
  "h-10 w-full rounded-lg border-0 bg-n-alpha-black2 px-3 py-2 text-sm text-n-slate-12 outline outline-1 outline-n-weak transition-colors focus:outline-n-brand";

export default function CopilotSettingsPage() {
  const { accountId } = useOutletContext<ShellCtx>();
  const { tab } = useParams();
  const navigate = useNavigate();
  const activeTab = tab === "tools" ? "tools" : "general";

  const [assistants, setAssistants] = useState<AssistantItem[]>([]);
  const [showOnHome, setShowOnHome] = useState(false);
  const [assistantId, setAssistantId] = useState<number | null>(null);
  const [customTools, setCustomTools] = useState<CustomTool[]>([]);
  const [mcpServers, setMcpServers] = useState<McpServer[]>([]);
  const [loading, setLoading] = useState(true);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  const [message, setMessage] = useState("");

  useEffect(() => {
    let active = true;
    setLoading(true);
    setError("");
    Promise.all([
      api<AccountPayload>(acct(accountId)),
      api<{ payload: AssistantItem[] }>(`${acct(accountId)}/captain/assistants`),
    ])
      .then(([account, assistantsRes]) => {
        if (!active) return;
        const copilot = account.settings?.copilot;
        setShowOnHome(Boolean(copilot?.show_on_home));
        setAssistantId(copilot?.assistant_id ?? null);
        setAssistants(assistantsRes.payload ?? []);
      })
      .catch((e) => {
        if (active) setError(e instanceof Error ? e.message : "Failed to load Copilot settings");
      })
      .finally(() => {
        if (active) setLoading(false);
      });
    return () => {
      active = false;
    };
  }, [accountId]);

  useEffect(() => {
    if (activeTab !== "tools") return;
    let active = true;
    const q = assistantId ? `?assistant_id=${assistantId}` : "";
    Promise.all([
      api<{ payload: CustomTool[] }>(`${acct(accountId)}/captain/custom_tools${q}`),
      api<{ payload: McpServer[] }>(`${acct(accountId)}/captain/mcp_servers${q}`),
    ])
      .then(([ctRes, mcpRes]) => {
        if (!active) return;
        setCustomTools(ctRes.payload ?? []);
        setMcpServers(mcpRes.payload ?? []);
      })
      .catch((e) => {
        if (active) setError(e instanceof Error ? e.message : "Failed to load Copilot tools");
      });
    return () => {
      active = false;
    };
  }, [accountId, activeTab, assistantId]);

  async function saveGeneral(e: React.FormEvent) {
    e.preventDefault();
    setBusy(true);
    setError("");
    setMessage("");
    try {
      const updated = await api<AccountPayload>(acct(accountId), {
        method: "PATCH",
        json: {
          settings: {
            copilot: {
              show_on_home: showOnHome,
              assistant_id: assistantId,
            },
          },
        },
      });
      const saved = updated.settings?.copilot;
      setShowOnHome(Boolean(saved?.show_on_home));
      setAssistantId(saved?.assistant_id ?? null);
      setMessage("Copilot settings saved.");
    } catch (e) {
      setError(e instanceof Error ? e.message : "Failed to update Copilot settings");
    } finally {
      setBusy(false);
    }
  }

  return (
    <section className="flex-1 overflow-auto bg-n-surface-1 px-6 py-6 text-n-slate-12">
      <div className="mx-auto max-w-4xl">
        <header className="border-b border-n-weak pb-4">
          <h1 className="font-inter-display text-xl font-semibold text-n-slate-12">
            Copilot
          </h1>
          <p className="mt-1 text-sm text-n-slate-11">
            Configure the default Copilot assistant, home visibility, and connected tools for your team.
          </p>
          <nav className="mt-4 flex gap-2" aria-label="Copilot settings tabs">
            <button
              type="button"
              onClick={() => navigate(`/accounts/${accountId}/settings/copilot`)}
              className={`rounded-lg px-3 py-1.5 text-sm font-medium transition ${
                activeTab === "general"
                  ? "bg-n-brand/10 text-n-brand"
                  : "text-n-slate-11 hover:bg-n-alpha-2"
              }`}
            >
              General
            </button>
            <button
              type="button"
              onClick={() => navigate(`/accounts/${accountId}/settings/copilot/tools`)}
              className={`rounded-lg px-3 py-1.5 text-sm font-medium transition ${
                activeTab === "tools"
                  ? "bg-n-brand/10 text-n-brand"
                  : "text-n-slate-11 hover:bg-n-alpha-2"
              }`}
            >
              Tools
            </button>
          </nav>
        </header>

        {error && (
          <p role="alert" className="mt-4 rounded-lg bg-n-ruby-3 px-3 py-2 text-sm text-n-ruby-11">
            {error}
          </p>
        )}
        {message && (
          <p role="status" className="mt-4 rounded-lg bg-n-teal-3 px-3 py-2 text-sm text-n-teal-11">
            {message}
          </p>
        )}

        {activeTab === "general" ? (
          <form onSubmit={saveGeneral} className="divide-y divide-n-weak">
            <div className="grid gap-6 py-6 md:grid-cols-[18rem_1fr]">
              <div>
                <h2 className="text-base font-medium text-n-slate-12">Home screen visibility</h2>
                <p className="mt-1 text-xs text-n-slate-11">
                  Display the Copilot ask bar on the agent home screen.
                </p>
              </div>
              <div className="flex items-center gap-3">
                <input
                  id="copilot-show-on-home"
                  type="checkbox"
                  checked={showOnHome}
                  disabled={loading || busy}
                  onChange={(e) => setShowOnHome(e.target.checked)}
                  className="size-4 rounded border-n-weak text-n-brand focus:ring-n-brand"
                />
                <label htmlFor="copilot-show-on-home" className="text-sm text-n-slate-12">
                  Show Copilot ask bar on home screen
                </label>
              </div>
            </div>

            <div className="grid gap-6 py-6 md:grid-cols-[18rem_1fr]">
              <div>
                <h2 className="text-base font-medium text-n-slate-12">Default assistant</h2>
                <p className="mt-1 text-xs text-n-slate-11">
                  Assistant used when agents start a new Copilot conversation.
                </p>
              </div>
              <div className="space-y-3">
                <select
                  aria-label="Default Copilot assistant"
                  value={assistantId ?? ""}
                  disabled={loading || busy}
                  onChange={(e) =>
                    setAssistantId(e.target.value ? Number(e.target.value) : null)
                  }
                  className={selectCls}
                >
                  <option value="">No default assistant</option>
                  {assistants.map((a) => (
                    <option key={a.id} value={a.id}>
                      {a.name} ({a.approved_responses_count ?? 0} FAQs · {a.inbox_ids?.length ?? 0} inboxes)
                    </option>
                  ))}
                </select>
                {assistants.length === 0 && !loading && (
                  <p className="text-xs text-n-slate-10">
                    No Captain assistants configured yet.{" "}
                    <Link
                      to={`/accounts/${accountId}/captain/assistants`}
                      className="text-n-brand underline"
                    >
                      Create an assistant
                    </Link>
                    .
                  </p>
                )}
              </div>
            </div>

            <div className="flex justify-end py-4">
              <Button type="submit" disabled={loading || busy}>
                {busy ? "Saving..." : "Save changes"}
              </Button>
            </div>
          </form>
        ) : (
          <div className="space-y-6 py-6">
            <div className="flex items-center justify-between">
              <div>
                <h2 className="text-base font-medium text-n-slate-12">Connected tools &amp; MCP</h2>
                <p className="mt-1 text-xs text-n-slate-11">
                  Custom HTTP tools and MCP servers available to your Copilot assistant.
                </p>
              </div>
              <Link
                to={`/accounts/${accountId}/captain/tools`}
                className="rounded-lg border border-n-weak px-3 py-1.5 text-sm text-n-brand hover:bg-n-alpha-1"
              >
                Manage in Captain
              </Link>
            </div>

            <div className="grid gap-4 md:grid-cols-2">
              <div className="rounded-xl border border-n-weak bg-n-solid-2 p-4">
                <h3 className="text-sm font-medium text-n-slate-12">
                  Custom tools ({customTools.length})
                </h3>
                {customTools.length === 0 ? (
                  <p className="mt-2 text-xs text-n-slate-10">No custom tools configured.</p>
                ) : (
                  <ul className="mt-3 space-y-2">
                    {customTools.map((tool) => (
                      <li key={tool.id} className="rounded-lg border border-n-weak p-2.5 text-xs">
                        <div className="flex items-center justify-between font-medium text-n-slate-12">
                          <span>{tool.title}</span>
                          <span className="text-n-slate-10">{tool.http_method}</span>
                        </div>
                        <p className="mt-0.5 truncate text-n-slate-11">{tool.endpoint_url}</p>
                      </li>
                    ))}
                  </ul>
                )}
              </div>

              <div className="rounded-xl border border-n-weak bg-n-solid-2 p-4">
                <h3 className="text-sm font-medium text-n-slate-12">
                  MCP servers ({mcpServers.length})
                </h3>
                {mcpServers.length === 0 ? (
                  <p className="mt-2 text-xs text-n-slate-10">No MCP servers configured.</p>
                ) : (
                  <ul className="mt-3 space-y-2">
                    {mcpServers.map((srv) => (
                      <li key={srv.id} className="rounded-lg border border-n-weak p-2.5 text-xs">
                        <div className="flex items-center justify-between font-medium text-n-slate-12">
                          <span>{srv.name}</span>
                          <span className="text-n-slate-10">{srv.status}</span>
                        </div>
                        <p className="mt-0.5 truncate text-n-slate-11">{srv.url}</p>
                      </li>
                    ))}
                  </ul>
                )}
              </div>
            </div>
          </div>
        )}
      </div>
    </section>
  );
}
