import { ArrowLeft } from "lucide-react";
import { useCallback, useEffect, useState } from "react";
import { Link, useOutletContext } from "react-router";
import { Dialog } from "~/components/next/Dialog";
import Button from "~/components/next/Button";
import Label from "~/components/next/Label";
import { acct, api } from "~/lib/api";
import { t } from "~/lib/i18n";
import type { ShellCtx } from "../../shell";
import { StripeCaptainSettings } from "./stripe-captain";

type StripeState = {
  account_id: string | null;
  connected_at?: string | null;
  mode?: string;
  reauthorization_required?: boolean;
};

// The upstream strings name Chatwoot.
const branded = (key: string) => t(key).replace(/Chatwoot/g, "Pulsar");
const disconnectNote = () => branded("STRIPE_INTEGRATION.DISCONNECT_NOTE");
const disconnectLabel = () => branded("STRIPE_INTEGRATION.DISCONNECT");

export default function StripeIntegrationPage() {
  const { accountId, me } = useOutletContext<ShellCtx>();
  const isAdmin = me.accounts.some((a) => a.id === accountId && a.role === "administrator");
  const base = acct(accountId);
  const [conn, setConn] = useState<StripeState | null>(null);
  const [loading, setLoading] = useState(true);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  const [features, setFeatures] = useState<Record<string, boolean>>({});
  const [confirming, setConfirming] = useState(false);
  const captain = isAdmin && !!features.captain_integration && !!features.captain_stripe;

  const load = useCallback(async () => {
    try {
      const s = await api<StripeState>(`${base}/integrations/stripe`);
      setConn(s);
    } catch {
      setConn(null);
    }
  }, [base]);

  useEffect(() => {
    let active = true;
    setLoading(true);
    const flags = api<{ features?: Record<string, boolean> }>(base)
      .then((a) => active && setFeatures(a.features ?? {}))
      .catch(() => {});
    Promise.all([load(), flags]).finally(() => {
      if (active) setLoading(false);
    });
    // The connection can change in another tab while this one is in the background.
    window.addEventListener("focus", load);
    return () => {
      active = false;
      window.removeEventListener("focus", load);
    };
  }, [load, base]);

  async function handleConnect() {
    setBusy(true);
    setError("");
    try {
      const r = await api<{ url: string }>(`${base}/integrations/stripe/auth`, { method: "POST", json: {} });
      window.location.href = r.url;
    } catch (e) {
      setError(e instanceof Error ? e.message : "Failed to start Stripe OAuth");
      setBusy(false);
    }
  }

  async function handleDisconnect() {
    setBusy(true);
    setError("");
    try {
      await api(`${base}/integrations/stripe`, { method: "DELETE" });
      setConn(null);
    } catch (e) {
      setError(e instanceof Error ? e.message : "Failed to disconnect Stripe");
    } finally {
      setBusy(false);
      setConfirming(false);
    }
  }

  return (
    <div className="flex-1 overflow-y-auto p-6 sm:p-8 text-n-slate-12">
      <Link to={`/accounts/${accountId}/settings/integrations`} className="inline-flex items-center gap-1 text-sm text-n-slate-11 hover:text-n-slate-12 mb-4">
        <ArrowLeft className="size-4" /> Integrations
      </Link>
      <h1 className="text-xl font-medium mb-2">Stripe</h1>
      <p className="text-sm text-n-slate-11 mb-6">Inspect customer subscriptions and recent invoices right inside the conversation sidebar.</p>
      {error && <p role="alert" className="mb-4 rounded-lg border border-n-ruby-7 bg-n-ruby-2 p-3 text-sm text-n-ruby-11">{error}</p>}

      {loading ? (
        <p className="text-sm text-n-slate-11">Loading...</p>
      ) : conn && captain ? (
        <div className="flex max-w-2xl flex-col gap-4">
          {conn.reauthorization_required && (
            <Button className="self-start" isLoading={busy} onClick={handleConnect} label={t("STRIPE_INTEGRATION.RECONNECT")} />
          )}
          <div className="flex flex-wrap items-center gap-x-4 gap-y-2 rounded-xl border border-n-weak bg-n-solid-1 px-4 py-3 text-sm">
            <span className="break-all font-mono text-xs">{conn.account_id}</span>
            <span className="text-n-slate-11">{t(`STRIPE_INTEGRATION.${conn.mode === "live" ? "LIVE" : "SANDBOX"}`)}</span>
            {conn.reauthorization_required ? (
              <Label compact color="amber" label={t("STRIPE_INTEGRATION.REAUTHORIZATION_REQUIRED")} />
            ) : (
              <Label compact color="teal" label={t("STRIPE_INTEGRATION.CONNECTED")} />
            )}
            <a
              href={`https://dashboard.stripe.com/${conn.account_id}/${conn.mode === "live" ? "" : "test/"}dashboard`}
              target="_blank"
              rel="noopener noreferrer"
              className="ms-auto text-n-blue-11 hover:underline"
            >
              {t("STRIPE_INTEGRATION.OPEN_STRIPE")}
            </a>
          </div>
          <div className="flex items-center justify-between gap-3 rounded-xl border border-n-weak bg-n-solid-1 p-4 text-sm">
            <div>
              <h2 className="font-medium">{t("STRIPE_INTEGRATION.SIDEBAR.BILLING_CARD.TITLE")}</h2>
              <p className="mt-1 text-n-slate-11">{t("STRIPE_INTEGRATION.SIDEBAR.BILLING_CARD.NOTE")}</p>
            </div>
            <Label compact color="teal" label={t("STRIPE_INTEGRATION.SIDEBAR.BILLING_CARD.VISIBLE")} />
          </div>
          {!conn.reauthorization_required && (
            <StripeCaptainSettings key={`${conn.account_id}-${conn.connected_at}`} base={base} onConflict={load} />
          )}
          <div className="flex flex-col gap-3 rounded-xl border border-n-weak bg-n-solid-1 p-4 text-sm sm:flex-row sm:items-center sm:justify-between">
            <div>
              <h2 className="font-medium">{t("STRIPE_INTEGRATION.DISCONNECT_TITLE")}</h2>
              <p className="mt-1 text-n-slate-11">{disconnectNote()}</p>
            </div>
            <Button sm outline ruby className="shrink-0" disabled={busy} onClick={() => setConfirming(true)} label={disconnectLabel()} />
          </div>
        </div>
      ) : conn ? (
        <div className="max-w-xl space-y-4 rounded-xl border border-n-weak bg-n-solid-1 p-6">
          <div className="text-sm font-medium text-n-teal-11">Stripe connected ({conn.mode})</div>
          <div className="text-xs text-n-slate-11">Account: <span className="font-mono">{conn.account_id}</span></div>
          {conn.connected_at && <div className="text-xs text-n-slate-11">Connected: {conn.connected_at}</div>}
          <Button solid ruby disabled={busy} onClick={() => setConfirming(true)} label="Disconnect Stripe" />
        </div>
      ) : (
        <div className="max-w-xl space-y-4 rounded-xl border border-n-weak bg-n-solid-1 p-6">
          <Button solid blue isLoading={busy} onClick={handleConnect} label="Connect Stripe" />
        </div>
      )}
      {confirming && (
        <Dialog title={t("STRIPE_INTEGRATION.DISCONNECT_TITLE")} onClose={() => !busy && setConfirming(false)}>
          <p className="text-sm text-n-slate-11">{disconnectNote()}</p>
          <div className="mt-4 flex justify-end gap-2">
            <Button faded slate sm label={t("PULSAR_WHATSAPP.CANCEL")} disabled={busy} onClick={() => setConfirming(false)} />
            <Button ruby sm isLoading={busy} label={disconnectLabel()} onClick={handleDisconnect} />
          </div>
        </Dialog>
      )}
    </div>
  );
}
