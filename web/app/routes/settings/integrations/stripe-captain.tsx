// Ports chatwoot settings/integrations/StripeCaptainSettings.vue.
import { ChevronDown, CreditCard, Pencil, ReceiptText, Repeat, UserRoundSearch } from "lucide-react";
import { useEffect, useRef, useState } from "react";
import Button from "~/components/next/Button";
import Switch from "~/components/next/Switch";
import { api, ApiError } from "~/lib/api";
import { t } from "~/lib/i18n";
import { refundSummary, type RefundLimits } from "~/lib/stripeRefunds";
import { RefundLimitsDialog } from "./stripe-refund-limits";

type Settings = {
  enabled: boolean;
  disabled_tools: string[];
  refund_limits: RefundLimits | null;
  policy_revision: string;
  hook_id: number;
  stripe_account_id: string;
  mode: "live" | "sandbox";
};

const K = "STRIPE_INTEGRATION.CAPTAIN";
const TOOLS = [
  { id: "stripe_find_customer", key: "FIND_CUSTOMER", Icon: UserRoundSearch },
  { id: "stripe_payment_list", key: "PAYMENT_LIST", Icon: CreditCard },
  { id: "stripe_invoice_list", key: "INVOICE_LIST", Icon: ReceiptText },
  { id: "stripe_subscription_list", key: "SUBSCRIPTION_LIST", Icon: Repeat },
];

type Notice = { tone: "ok" | "error"; text: string };

export function StripeCaptainSettings({ base, onConflict }: { base: string; onConflict: () => void }) {
  const url = `${base}/captain/stripe_settings`;
  const [settings, setSettings] = useState<Settings | null>(null);
  const [saving, setSaving] = useState(false);
  const [notice, setNotice] = useState<Notice | null>(null);
  const [dialog, setDialog] = useState<{ action: "enable" | "edit"; initial: RefundLimits | null; revision: string } | null>(null);
  // Remembers the limits after refunds are switched off, to prefill the dialog.
  const lastLimits = useRef<RefundLimits | null>(null);

  function apply(next: Settings) {
    if (next.refund_limits) lastLimits.current = next.refund_limits;
    setSettings(next);
  }

  useEffect(() => {
    let active = true;
    api<Settings>(url)
      .then((next) => active && apply(next))
      .catch(() => active && setNotice({ tone: "error", text: t(`${K}.API.LOAD_ERROR`) }));
    return () => {
      active = false;
    };
  }, [url]);

  async function save(payload: Record<string, unknown>) {
    if (!settings || saving) return false;
    setSaving(true);
    setNotice(null);
    try {
      apply(
        await api<Settings>(url, {
          method: "PUT",
          // The server refuses the change if the Stripe connection was swapped meanwhile.
          json: {
            expected_hook_id: settings.hook_id,
            expected_stripe_account_id: settings.stripe_account_id,
            expected_mode: settings.mode,
            ...payload,
          },
        }),
      );
      setNotice({ tone: "ok", text: t(`${K}.API.SUCCESS`) });
      return true;
    } catch (e) {
      if (e instanceof ApiError && e.status === 409) {
        const latest = (e.body as { settings?: Settings } | null)?.settings ?? (await api<Settings>(url).catch(() => null));
        if (latest) apply(latest);
        setDialog(null);
        onConflict();
        setNotice({ tone: "error", text: t(`${K}.API.CONFLICT`) });
      } else {
        setNotice({ tone: "error", text: t(`${K}.API.ERROR`) });
      }
      return false;
    } finally {
      setSaving(false);
    }
  }

  async function saveLimits(limits: RefundLimits) {
    if (!dialog) return;
    const saved = await save({
      refund_limits: limits,
      refund_limits_action: dialog.action,
      ...(dialog.action === "edit" && { expected_revision: dialog.revision }),
    });
    if (saved) setDialog(null);
  }

  const billingOn = settings?.enabled ?? false;
  const limits = billingOn ? settings?.refund_limits ?? null : null;
  const summary = limits && refundSummary(limits);
  const disabledTools = settings?.disabled_tools ?? [];
  // Switches stay focusable while saving; disabling them would drop keyboard focus.
  const busy = { "aria-disabled": saving, className: saving ? "opacity-50" : "" };

  const openDialog = (action: "enable" | "edit") => {
    if (!settings || saving) return;
    setNotice(null);
    setDialog({ action, initial: action === "edit" ? settings.refund_limits : lastLimits.current, revision: settings.policy_revision });
  };

  return (
    <section aria-labelledby="stripe-captain-title" className="rounded-xl border border-n-weak bg-n-solid-1">
      <header className="border-b border-n-weak p-4">
        <h2 id="stripe-captain-title" className="text-sm font-medium">{t(`${K}.TITLE`)}</h2>
        <p className="mt-1 text-sm text-n-slate-11">{t(`${K}.NOTE`)}</p>
      </header>
      {notice && (
        <p role={notice.tone === "ok" ? "status" : "alert"} className={`px-4 pt-3 text-sm ${notice.tone === "ok" ? "text-n-teal-11" : "text-n-ruby-11"}`}>
          {notice.text}
        </p>
      )}
      {settings && (
        <div className="divide-y divide-n-weak">
          <div className="flex flex-col gap-1 py-3">
            <div className="flex items-center justify-between gap-3 px-4">
              <span className="text-sm font-medium">{t(`${K}.BILLING.TITLE`)}</span>
              <Switch {...busy} aria-label={t(`${K}.BILLING.TITLE`)} modelValue={billingOn} onModelValueChange={(enabled) => void save({ enabled })} />
            </div>
            <p className="px-4 text-sm text-n-slate-11">{t(`${K}.BILLING.NOTE`)}</p>
            {billingOn && (
              <details className="group">
                <summary className="flex cursor-pointer list-none items-center gap-2 px-4 pt-2 text-sm group-open:pb-2">
                  <ChevronDown className="size-4 text-n-slate-11 group-open:rotate-180" />
                  {t(`${K}.BILLING.ADVANCED`)}
                  <span className="ms-auto text-n-slate-11">
                    {t(`${K}.BILLING.ACCESS`, { enabled: TOOLS.filter((tool) => !disabledTools.includes(tool.id)).length, total: TOOLS.length })}
                  </span>
                </summary>
                <ul>
                  {TOOLS.map(({ id, key, Icon }) => (
                    <li key={id} className="flex items-center gap-3 px-4 py-1.5">
                      <span className="grid size-8 shrink-0 place-items-center rounded-lg outline outline-1 -outline-offset-1 outline-n-weak">
                        <Icon className="size-4 text-n-slate-11" />
                      </span>
                      <span className="flex min-w-0 flex-1 flex-col text-sm">
                        <span className="font-medium">{t(`${K}.TOOLS.${key}.TITLE`)}</span>
                        <span className="text-n-slate-11">{t(`${K}.TOOLS.${key}.NOTE`)}</span>
                      </span>
                      <Switch
                        {...busy}
                        aria-label={t(`${K}.TOOLS.${key}.TITLE`)}
                        modelValue={!disabledTools.includes(id)}
                        onModelValueChange={(enabled) => void save({ tool: { id, enabled } })}
                      />
                    </li>
                  ))}
                </ul>
              </details>
            )}
          </div>
          <div className="flex flex-col gap-1 py-3">
            <div className="flex items-center justify-between gap-3 px-4">
              <span className="text-sm font-medium">{t(`${K}.REFUNDS.TITLE`)}</span>
              <Switch
                {...busy}
                disabled={!billingOn}
                aria-label={t(`${K}.REFUNDS.TITLE`)}
                modelValue={!!limits}
                onModelValueChange={(on) => (on ? openDialog("enable") : void save({ refund_limits: null }))}
              />
            </div>
            <p className={`px-4 text-sm ${billingOn ? "text-n-slate-11" : "text-n-amber-11"}`}>
              {t(`${K}.REFUNDS.${billingOn ? "NOTE" : "LOCKED"}`)}
            </p>
            {summary && (
              <div className="flex flex-col gap-2 px-4 pt-3 text-sm">
                <div className="flex flex-wrap items-center gap-3">
                  <dl className="grid min-w-0 flex-1 grid-cols-1 gap-4 sm:grid-cols-3">
                    {[
                      [t(`${K}.REFUNDS.MAX_AMOUNT.TITLE`), summary.amounts],
                      [t(`${K}.REFUNDS.PAYMENT_AGE.TITLE`), summary.age],
                      [t(`${K}.REFUNDS.SUMMARY.PER_CUSTOMER`), summary.countLimit],
                    ].map(([label, value]) => (
                      <div key={label} className="min-w-0">
                        <dt className="text-n-slate-11">{label}</dt>
                        <dd className="font-medium tabular-nums">{value}</dd>
                      </div>
                    ))}
                  </dl>
                  <Button sm faded slate className="[&>svg]:size-4" icon={Pencil} label={t(`${K}.REFUNDS.EDIT_LIMITS`)} onClick={() => openDialog("edit")} />
                </div>
                <p className="text-n-slate-11">{t(`${K}.REFUNDS.DISABLE_NOTE`)}</p>
              </div>
            )}
          </div>
        </div>
      )}
      {dialog && (
        <RefundLimitsDialog
          initial={dialog.initial}
          enabling={dialog.action === "enable"}
          saving={saving}
          error={notice?.tone === "error" ? notice.text : ""}
          onClose={() => setDialog(null)}
          onSave={(next) => void saveLimits(next)}
        />
      )}
    </section>
  );
}
