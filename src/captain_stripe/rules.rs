//! The refund rules an admin set. Each one is checked in code against what Stripe returns, so the model cannot talk
//! its way past them. A broken rule refuses, and the refund request is never sent.

use serde_json::Value;

use super::client::{Error, Result};

const NOT_SENT: &str = "The refund was not sent to Stripe, so nothing changed. Do not try this payment again. Tell the \
customer you cannot make this refund here, and offer to connect them with a support agent.";

pub(crate) fn refundable_amount(charge: &Value) -> i64 {
    let captured = charge["amount_captured"]
        .as_i64()
        .or_else(|| charge["amount"].as_i64());
    // A payment whose amounts cannot be read has nothing to refund
    match (captured, charge["amount_refunded"].as_i64()) {
        (Some(captured), Some(refunded)) => captured - refunded,
        _ => 0,
    }
}

fn refuse(reason: &str) -> Result<()> {
    Err(Error::refused(format!("{reason} {NOT_SENT}")))
}

pub(crate) fn count_reached() -> Result<()> {
    refuse("This customer has reached the number of refunds allowed for now.")
}

/// The rules that need only the payment itself. Anything Stripe did not state counts against the refund.
pub(crate) fn check_payment(limits: &Value, charge: &Value, now: i64) -> Result<()> {
    if charge["status"] != "succeeded" || charge["paid"] != true || charge["captured"] == false {
        return refuse("This payment did not succeed, so there is nothing to refund.");
    }
    let amount = refundable_amount(charge);
    if charge["refunded"] == true || amount <= 0 {
        return refuse("This payment is already fully refunded.");
    }
    if charge["disputed"] != false {
        return refuse("This payment is disputed with the bank, so it cannot be refunded here.");
    }
    // A limit is saved per currency, in that currency's smallest unit, so 5000 for USD is never read as 5000 yen
    let currency = charge["currency"].as_str().unwrap_or("").to_lowercase();
    let Some(limit) = limits["max_amounts"][&currency].as_i64() else {
        return refuse("Refunds in the currency of this payment are not allowed here.");
    };
    if amount > limit {
        return refuse("The amount is above the refund limit set for this currency.");
    }
    let max_age = limits["max_payment_age_days"].as_i64().unwrap_or(0) * 86_400;
    if charge["created"]
        .as_i64()
        .is_none_or(|created| created < now - max_age)
    {
        return refuse("The payment is older than the refund window.");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn charge(change: Value) -> Value {
        let mut c = json!({ "status": "succeeded", "paid": true, "captured": true, "amount": 1500,
            "amount_captured": 1500, "amount_refunded": 0, "currency": "usd", "disputed": false,
            "refunded": false, "created": 1_000_000 });
        for (k, v) in change.as_object().unwrap() {
            c[k] = v.clone();
        }
        c
    }

    fn reason(change: Value) -> String {
        let limits = json!({ "max_amounts": { "usd": 1500 }, "max_payment_age_days": 1 });
        match check_payment(&limits, &charge(change), 1_000_000 + 86_400) {
            Ok(()) => "ok".into(),
            Err(Error::Refused(m)) => m,
            Err(e) => panic!("{e:?}"),
        }
    }

    #[test]
    fn each_rule_refuses() {
        assert_eq!(reason(json!({})), "ok");
        for (change, text) in [
            (json!({ "status": "failed" }), "did not succeed"),
            (json!({ "paid": false }), "did not succeed"),
            (json!({ "captured": false }), "did not succeed"),
            (json!({ "refunded": true }), "already fully refunded"),
            (json!({ "amount_refunded": 1500 }), "already fully refunded"),
            (json!({ "amount_refunded": null }), "already fully refunded"),
            (json!({ "disputed": true }), "disputed"),
            (json!({ "disputed": null }), "disputed"),
            (json!({ "currency": "eur" }), "currency"),
            (json!({ "amount_captured": 1501 }), "above the refund limit"),
            (json!({ "created": 999_999 }), "older than"),
        ] {
            assert!(reason(change.clone()).contains(text), "{change}");
        }
    }
}
