import { describe, expect, test } from "bun:test";
import {
  fromStripeAmount,
  isAmountValid,
  limitsError,
  refundSummary,
  stripeCurrencyDigits,
  toDraft,
  toRefundLimits,
  toStripeAmount,
  type LimitsDraft,
} from "./stripeRefunds";

const draft = (over: Partial<LimitsDraft> = {}): LimitsDraft => ({
  amounts: [{ currency: "USD", amount: "50" }],
  age: "30",
  count: "2",
  period: "30",
  ...over,
});

describe("Stripe minor units (#17127)", () => {
  test("digits follow Stripe, not the locale", () => {
    expect(stripeCurrencyDigits("usd")).toBe(2);
    expect(stripeCurrencyDigits("JPY")).toBe(0);
    expect(stripeCurrencyDigits("krw")).toBe(0);
    expect(stripeCurrencyDigits("MGA")).toBe(0);
    expect(stripeCurrencyDigits("KWD")).toBe(3);
    // Intl shows IDR, ISK and UGX without decimals, Stripe still counts them in hundredths.
    expect(stripeCurrencyDigits("IDR")).toBe(2);
    expect(stripeCurrencyDigits("ISK")).toBe(2);
    expect(stripeCurrencyDigits("UGX")).toBe(2);
  });

  test("converts both ways without float drift", () => {
    expect(toStripeAmount("0.29", "USD")).toBe(29);
    expect(toStripeAmount("5000", "JPY")).toBe(5000);
    expect(toStripeAmount("1.234", "BHD")).toBe(1234);
    expect(toStripeAmount("150000", "IDR")).toBe(15000000);
    expect(fromStripeAmount(5000, "usd")).toBe(50);
    expect(fromStripeAmount(5000, "jpy")).toBe(5000);
  });

  test("refuses amounts that would be rounded or out of range", () => {
    expect(isAmountValid("USD", "10.999")).toBe(false);
    expect(isAmountValid("JPY", "100.5")).toBe(false);
    expect(isAmountValid("KWD", "1.2345")).toBe(false);
    expect(isAmountValid("USD", "0")).toBe(false);
    expect(isAmountValid("USD", "-5")).toBe(false);
    expect(isAmountValid("", "5")).toBe(false);
    expect(isAmountValid("USD", "999999.99")).toBe(true);
    expect(isAmountValid("USD", "1000000")).toBe(false);
    expect(isAmountValid("JPY", "99999999")).toBe(true);
    expect(isAmountValid("JPY", "100000000")).toBe(false);
  });
});

describe("refund limits", () => {
  test("builds the payload with lowercase codes and minor units", () => {
    const amounts = [{ currency: "USD", amount: "50.5" }, { currency: "JPY", amount: "7000" }];
    expect(toRefundLimits(draft({ amounts }))).toEqual({
      max_amounts: { usd: 5050, jpy: 7000 },
      max_payment_age_days: 30,
      max_refunds: 2,
      refund_period_days: 30,
    });
  });

  test("round trips saved limits", () => {
    const limits = { max_amounts: { usd: 5000, jpy: 5000, kwd: 5000 }, max_payment_age_days: 1, max_refunds: 100, refund_period_days: 365 };
    expect(toRefundLimits(toDraft(limits))).toEqual(limits);
  });

  test("is null while incomplete, duplicated or out of range", () => {
    expect(toRefundLimits(toDraft(null))).toBe(null);
    expect(toRefundLimits(draft({ amounts: [] }))).toBe(null);
    const twice = [{ currency: "USD", amount: "1" }, { currency: "usd", amount: "2" }];
    expect(toRefundLimits(draft({ amounts: twice }))).toBe(null);
    expect(toRefundLimits(draft({ age: "366" }))).toBe(null);
    expect(toRefundLimits(draft({ count: "101" }))).toBe(null);
    expect(toRefundLimits(draft({ period: "1.5" }))).toBe(null);
  });

  test("explains the wrong field, not the empty ones", () => {
    expect(limitsError(toDraft(null))).toBe("");
    expect(limitsError(draft({ amounts: [{ currency: "JPY", amount: "1.5" }] }))).toBe(
      "Enter a positive amount in JPY with no more than 0 decimal places, up to 99999999.",
    );
    expect(limitsError(draft({ age: "0" }))).toContain("1 to 365");
    expect(limitsError(draft({ count: "101" }))).toContain("1 to 100");
  });

  test("states the rule in words", () => {
    const limits = {
      max_amounts: { usd: 5000, jpy: 5000, eur: 100, gbp: 100 },
      max_payment_age_days: 1,
      max_refunds: 2,
      refund_period_days: 30,
    };
    expect(refundSummary(limits).preview).toBe(
      "Captain can refund up to 50 USD, 5000 JPY, 1 EUR and 1 more currency per payment within 1 day of purchase. Each customer can receive up to 2 refunds in any 30 days.",
    );
  });
});
