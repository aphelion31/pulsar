// Ports chatwoot helper/stripeHelper.js, useRefundSummary.js and the refund limits dialog rules.
import { t } from "~/lib/i18n";

// Stripe API units, independent of the locale's display precision.
const ZERO_DECIMAL = ["BIF", "CLP", "DJF", "GNF", "JPY", "KMF", "KRW", "MGA", "PYG", "RWF", "VND", "VUV", "XAF", "XOF", "XPF"];
const THREE_DECIMAL = ["BHD", "JOD", "KWD", "OMR", "TND"];

export const MAX_CURRENCIES = 30;
/** Stripe accepts amounts of up to eight digits, in the smallest unit. */
export const MAX_AMOUNT = 99999999;
export const MAX_DAYS = 365;
export const MAX_REFUNDS = 100;

export type RefundLimits = {
  /** Lowercase currency code to amount in the currency's smallest unit. */
  max_amounts: Record<string, number>;
  max_payment_age_days: number;
  max_refunds: number;
  refund_period_days: number;
};

/** What the dialog fields hold: the raw input text. */
export type LimitsDraft = {
  amounts: Array<{ currency: string; amount: string }>;
  age: string;
  count: string;
  period: string;
};

export function stripeCurrencyDigits(currency: string): number {
  const code = currency.toUpperCase();
  if (ZERO_DECIMAL.includes(code)) return 0;
  return THREE_DECIMAL.includes(code) ? 3 : 2;
}

export const toStripeAmount = (amount: string | number, currency: string) =>
  Math.round(Number(amount) * 10 ** stripeCurrencyDigits(currency));

export const fromStripeAmount = (amount: number, currency: string) => amount / 10 ** stripeCurrencyDigits(currency);

/** Rejects amounts with more decimals than the currency has, instead of rounding money silently. */
export function isAmountValid(currency: string, amount: string): boolean {
  if (!currency || amount === "") return false;
  const units = toStripeAmount(amount, currency);
  return fromStripeAmount(units, currency) === Number(amount) && units >= 1 && units <= MAX_AMOUNT;
}

const isWhole = (value: string, max: number) => {
  const n = Number(value);
  return Number.isInteger(n) && n >= 1 && n <= max;
};

/** The limits to send, or null while any field is missing or invalid. */
export function toRefundLimits({ amounts, age, count, period }: LimitsDraft): RefundLimits | null {
  const codes = new Set(amounts.map((row) => row.currency.toLowerCase()));
  const valid =
    amounts.length >= 1 &&
    amounts.length <= MAX_CURRENCIES &&
    codes.size === amounts.length &&
    amounts.every((row) => isAmountValid(row.currency, row.amount)) &&
    isWhole(age, MAX_DAYS) &&
    isWhole(count, MAX_REFUNDS) &&
    isWhole(period, MAX_DAYS);
  if (!valid) return null;
  return {
    max_amounts: Object.fromEntries(amounts.map((row) => [row.currency.toLowerCase(), toStripeAmount(row.amount, row.currency)])),
    max_payment_age_days: Number(age),
    max_refunds: Number(count),
    refund_period_days: Number(period),
  };
}

/** A message for the first filled-in field that is wrong. Empty fields are not reported. */
export function limitsError({ amounts, age, count, period }: LimitsDraft): string {
  const bad = amounts.find((row) => row.currency && row.amount !== "" && !isAmountValid(row.currency, row.amount));
  if (bad) {
    return t("STRIPE_INTEGRATION.CAPTAIN.REFUNDS.INVALID_AMOUNT", {
      currency: bad.currency,
      digits: stripeCurrencyDigits(bad.currency),
      maximum: fromStripeAmount(MAX_AMOUNT, bad.currency),
    });
  }
  if ([age, period].some((v) => v !== "" && !isWhole(v, MAX_DAYS))) return t("STRIPE_INTEGRATION.CAPTAIN.REFUNDS.INVALID_DAYS");
  if (count !== "" && !isWhole(count, MAX_REFUNDS)) return t("STRIPE_INTEGRATION.CAPTAIN.REFUNDS.INVALID_COUNT");
  return "";
}

export function toDraft(limits: RefundLimits | null): LimitsDraft {
  if (!limits) return { amounts: [{ currency: "", amount: "" }], age: "", count: "", period: "" };
  return {
    amounts: Object.entries(limits.max_amounts).map(([currency, units]) => ({
      currency: currency.toUpperCase(),
      amount: String(fromStripeAmount(units, currency)),
    })),
    age: String(limits.max_payment_age_days),
    count: String(limits.max_refunds),
    period: String(limits.refund_period_days),
  };
}

const VISIBLE_CURRENCIES = 3;
const days = (count: number) => t("STRIPE_INTEGRATION.CAPTAIN.REFUNDS.SUMMARY.DAYS", { count });

export function refundSummary(limits: RefundLimits) {
  const values = Object.entries(limits.max_amounts).map(
    ([currency, units]) => `${fromStripeAmount(units, currency)} ${currency.toUpperCase()}`,
  );
  const shown = values.slice(0, VISIBLE_CURRENCIES).join(", ");
  const hidden = values.length - VISIBLE_CURRENCIES;
  const amounts =
    hidden > 0 ? t("STRIPE_INTEGRATION.CAPTAIN.REFUNDS.SUMMARY.MORE_CURRENCIES", { amounts: shown, count: hidden }) : shown;
  const countLimit = t("STRIPE_INTEGRATION.CAPTAIN.REFUNDS.SUMMARY.COUNT", {
    refunds: t("STRIPE_INTEGRATION.CAPTAIN.REFUNDS.SUMMARY.REFUNDS", { count: limits.max_refunds }),
    period: days(limits.refund_period_days),
  });
  return {
    amounts,
    countLimit,
    age: t("STRIPE_INTEGRATION.CAPTAIN.REFUNDS.SUMMARY.PAYMENT_AGE", { count: limits.max_payment_age_days }),
    preview: t("STRIPE_INTEGRATION.CAPTAIN.REFUNDS.SUMMARY.PREVIEW", {
      amounts,
      age: days(limits.max_payment_age_days),
      limit: countLimit,
    }),
  };
}
