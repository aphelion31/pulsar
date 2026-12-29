import { Plus, Trash2 } from "lucide-react";
import { useRef, useState, type FormEvent } from "react";
import { Dialog } from "~/components/next/Dialog";
import Button from "~/components/next/Button";
import Input from "~/components/next/Input";
import { t } from "~/lib/i18n";
import {
  limitsError,
  MAX_CURRENCIES,
  MAX_DAYS,
  MAX_REFUNDS,
  refundSummary,
  toDraft,
  toRefundLimits,
  type RefundLimits,
} from "~/lib/stripeRefunds";

const K = "STRIPE_INTEGRATION.CAPTAIN.REFUNDS";
const CURRENCIES = Intl.supportedValuesOf("currency");

/** Mounted only while open, so the draft starts from `initial` every time. */
export function RefundLimitsDialog({
  initial,
  enabling,
  saving,
  error,
  onClose,
  onSave,
}: {
  initial: RefundLimits | null;
  enabling: boolean;
  saving: boolean;
  error: string;
  onClose: () => void;
  onSave: (limits: RefundLimits) => void;
}) {
  const [draft, setDraft] = useState(() => {
    const d = toDraft(initial);
    return { ...d, amounts: d.amounts.map((row, id) => ({ ...row, id })) };
  });
  const nextId = useRef(draft.amounts.length);
  const limits = toRefundLimits(draft);
  const invalid = limits ? "" : limitsError(draft);

  const setRow = (id: number, patch: { currency?: string; amount?: string }) =>
    setDraft((d) => ({ ...d, amounts: d.amounts.map((row) => (row.id === id ? { ...row, ...patch } : row)) }));

  function submit(e: FormEvent) {
    e.preventDefault();
    if (limits && !saving) onSave(limits);
  }

  const number = (field: "age" | "count" | "period", label: string, max: number) => (
    <Input
      type="number"
      className="w-20"
      min="1"
      max={String(max)}
      aria-label={label}
      modelValue={draft[field]}
      onInput={(e) => {
        const value = e.currentTarget.value;
        setDraft((d) => ({ ...d, [field]: value }));
      }}
    />
  );

  return (
    <Dialog title={t(`${K}.DIALOG.TITLE`)} onClose={() => !saving && onClose()}>
      <form noValidate onSubmit={submit} className="flex flex-col gap-4 text-sm">
        <p className="text-n-slate-11">{t(`${K}.DIALOG.NOTE`)}</p>
        <fieldset className="flex flex-col items-start gap-2">
          <legend className="mb-2 font-medium">{t(`${K}.MAX_AMOUNT.TITLE`)}</legend>
          {draft.amounts.map((row) => (
            <div key={row.id} className="flex w-full items-center gap-2">
              <select
                aria-label={t(`${K}.MAX_AMOUNT.CURRENCY`)}
                value={row.currency}
                onChange={(e) => setRow(row.id, { currency: e.target.value })}
                className="!mb-0 h-10 w-32 shrink-0 rounded-lg bg-n-alpha-black2 px-3 text-sm outline outline-1 -outline-offset-1 outline-n-weak focus:outline-n-brand"
              >
                <option value="">{t(`${K}.MAX_AMOUNT.CURRENCY`)}</option>
                {[...new Set([row.currency, ...CURRENCIES])]
                  .filter((code) => code && (code === row.currency || !draft.amounts.some((other) => other.currency === code)))
                  .map((code) => (
                    <option key={code} value={code}>{code}</option>
                  ))}
              </select>
              <div className="min-w-0 flex-1">
                <Input
                  type="number"
                  step="any"
                  min="0"
                  aria-label={`${t(`${K}.MAX_AMOUNT.AMOUNT`)} ${row.currency}`.trim()}
                  placeholder={t(`${K}.MAX_AMOUNT.AMOUNT`)}
                  modelValue={row.amount}
                  onInput={(e) => setRow(row.id, { amount: e.currentTarget.value })}
                />
              </div>
              {draft.amounts.length > 1 && (
                <Button
                  type="button"
                  ghost
                  slate
                  icon={Trash2}
                  className="[&>svg]:size-4"
                  aria-label={`${t(`${K}.MAX_AMOUNT.REMOVE`)} ${row.currency}`.trim()}
                  onClick={() => setDraft((d) => ({ ...d, amounts: d.amounts.filter((other) => other.id !== row.id) }))}
                />
              )}
            </div>
          ))}
          {draft.amounts.length < MAX_CURRENCIES && (
            <Button
              type="button"
              link
              slate
              sm
              icon={Plus}
              className="[&>svg]:size-4"
              label={t(`${K}.MAX_AMOUNT.ADD`)}
              onClick={() => {
                const id = nextId.current++;
                setDraft((d) => ({ ...d, amounts: [...d.amounts, { id, currency: "", amount: "" }] }));
              }}
            />
          )}
        </fieldset>

        <fieldset>
          <legend className="mb-2 font-medium">{t(`${K}.PAYMENT_AGE.TITLE`)}</legend>
          <div className="flex items-center gap-2 text-n-slate-11">
            {number("age", t(`${K}.PAYMENT_AGE.TITLE`), MAX_DAYS)}
            {t(`${K}.PAYMENT_AGE.AFTER`, { count: Number(draft.age) })}
          </div>
        </fieldset>

        <fieldset>
          <legend className="mb-2 font-medium">{t(`${K}.COUNT.HEADING`)}</legend>
          <div className="flex flex-wrap items-center gap-2 text-n-slate-11">
            {number("count", t(`${K}.COUNT.TITLE`), MAX_REFUNDS)}
            {t(`${K}.COUNT.WITHIN`, { count: Number(draft.count) })}
            {number("period", t(`${K}.COUNT.PERIOD`), MAX_DAYS)}
            {t(`${K}.COUNT.DAYS`, { count: Number(draft.period) })}
          </div>
        </fieldset>

        {limits && <p aria-live="polite" className="text-n-slate-11">{refundSummary(limits).preview}</p>}
        {invalid && <p role="alert" className="text-n-amber-11">{invalid}</p>}
        {error && <p role="alert" className="text-n-ruby-11">{error}</p>}

        <div className="flex justify-end gap-2">
          <Button type="button" faded slate sm label={t("PULSAR_WHATSAPP.CANCEL")} disabled={saving} onClick={onClose} />
          <Button type="submit" sm isLoading={saving} disabled={!limits} label={t(`${K}.DIALOG.${enabling ? "ENABLE" : "SAVE"}`)} />
        </div>
      </form>
    </Dialog>
  );
}
